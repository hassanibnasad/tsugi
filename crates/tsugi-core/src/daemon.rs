//! # Idle-Timeout Inference Daemon Manager
//!
//! Manages an on-demand local `llama-server` process optimized for CPU-only
//! 8 GB laptops (`mmap`, physical-core threads, `q8_0` KV-cache quantization,
//! and KV prefix caching) with deterministic idle auto-shutdown.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::config::config_dir;
use crate::engine::{find_llama_server_with_config, select_model_tier};
use crate::types::{resolve_inference_budgets, InferenceRoute, ModelTier, TsugiConfig, TsugiError};

/// Persisted state of the active local `llama-server` daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonState {
    pub pid: u32,
    pub port: u16,
    pub model_path: PathBuf,
    pub tier: ModelTier,
    pub started_at_unix: u64,
    pub last_active_unix: u64,
    #[serde(default)]
    pub ctx_size: Option<usize>,
}

fn daemon_state_matches(state: &DaemonState, model_path: &Path, ctx_size: usize) -> bool {
    let ctx_matches = state.ctx_size.map_or(ctx_size == 2048, |c| c == ctx_size);
    state.model_path == model_path && ctx_matches
}

/// Live status summary returned by `daemon_status()`.
#[derive(Debug, Clone)]
pub struct DaemonStatusReport {
    pub running: bool,
    pub healthy: bool,
    pub state: Option<DaemonState>,
    pub endpoint: Option<String>,
}

#[derive(Debug, Clone, Copy, Default)]
struct ServerCapabilities {
    kv_cache_type: bool,
    parallel: bool,
}

static SERVER_CAPS_CACHE: OnceLock<Mutex<Option<(PathBuf, ServerCapabilities)>>> = OnceLock::new();

pub fn daemon_state_path() -> PathBuf {
    config_dir().join("daemon.json")
}

pub fn daemon_lock_path() -> PathBuf {
    config_dir().join("daemon.lock")
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

struct SpawnLockGuard {
    path: PathBuf,
}

impl Drop for SpawnLockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn acquire_spawn_lock() -> Result<SpawnLockGuard, TsugiError> {
    let dir = config_dir();
    fs::create_dir_all(&dir)
        .map_err(|e| TsugiError::ConfigError(format!("Failed to create config dir: {e}")))?;
    let lock_path = daemon_lock_path();
    let deadline = Instant::now() + Duration::from_secs(12);

    loop {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(mut f) => {
                let _ = writeln!(f, "{}", std::process::id());
                return Ok(SpawnLockGuard { path: lock_path });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // Clear stale lock files older than 30s (e.g. after hard crash)
                if let Ok(meta) = fs::metadata(&lock_path)
                    && let Ok(modified) = meta.modified()
                        && modified.elapsed().unwrap_or_default() > Duration::from_secs(30) {
                            let _ = fs::remove_file(&lock_path);
                            continue;
                        }
                if Instant::now() >= deadline {
                    return Err(TsugiError::InferenceError(
                        "Timed out waiting for daemon spawn lock".to_string(),
                    ));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                return Err(TsugiError::ConfigError(format!(
                    "Failed to acquire daemon lock: {e}"
                )));
            }
        }
    }
}

pub fn read_daemon_state() -> Option<DaemonState> {
    let content = fs::read_to_string(daemon_state_path()).ok()?;
    serde_json::from_str(&content).ok()
}

pub fn write_daemon_state(state: &DaemonState) -> Result<(), TsugiError> {
    let dir = config_dir();
    fs::create_dir_all(&dir)
        .map_err(|e| TsugiError::ConfigError(format!("Failed to create config dir: {e}")))?;
    let json = serde_json::to_string_pretty(state)
        .map_err(|e| TsugiError::ConfigError(format!("Failed to serialize daemon state: {e}")))?;
    fs::write(daemon_state_path(), json)
        .map_err(|e| TsugiError::ConfigError(format!("Failed to write daemon state: {e}")))?;
    Ok(())
}

/// Update `last_active_unix` in `daemon.json` so the idle watchdog resets its countdown.
pub fn touch_daemon_activity() {
    if let Some(mut state) = read_daemon_state() {
        state.last_active_unix = unix_now();
        let _ = write_daemon_state(&state);
    }
}

/// Probe `GET /health` on `http://127.0.0.1:<port>/health`.
/// Returns `(tcp_open, http_ready)`.
pub fn probe_server_health(port: u16) -> (bool, bool) {
    let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    if TcpStream::connect_timeout(&addr, Duration::from_millis(150)).is_err() {
        return (false, false);
    }
    let client = match reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_millis(200))
        .timeout(Duration::from_millis(600))
        .build()
    {
        Ok(c) => c,
        Err(_) => return (true, false),
    };
    match client.get(format!("http://127.0.0.1:{port}/health")).send() {
        Ok(resp) => (true, resp.status().is_success()),
        Err(_) => (true, false),
    }
}

fn detect_server_capabilities(server_bin: &Path) -> ServerCapabilities {
    let cache = SERVER_CAPS_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some((ref cached_path, caps)) = *guard
            && cached_path == server_bin {
                return caps;
            }

    let mut caps = ServerCapabilities::default();
    if let Ok(out) = Command::new(server_bin)
        .arg("--help")
        .stdin(Stdio::null())
        .output()
    {
        let help_text = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        caps.kv_cache_type =
            help_text.contains("--cache-type-k") && help_text.contains("--cache-type-v");
        caps.parallel = help_text.contains("--parallel");
    }

    if let Ok(mut guard) = cache.lock() {
        *guard = Some((server_bin.to_path_buf(), caps));
    }
    caps
}

fn pick_available_port(preferred: u16) -> u16 {
    let fallback = if preferred == 0 { 8089 } else { preferred };
    if preferred != 0 && TcpListener::bind(("127.0.0.1", preferred)).is_ok() {
        return preferred;
    }
    TcpListener::bind(("127.0.0.1", 0))
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .unwrap_or(fallback)
}

/// Resolve the model path for the selected memory tier.
pub fn resolve_model_for_tier(config: &TsugiConfig, tier: ModelTier) -> Option<PathBuf> {
    match tier {
        ModelTier::Primary => config.primary_model_path.clone().filter(|p| p.exists()),
        ModelTier::Fallback => config
            .fallback_model_path
            .clone()
            .filter(|p| p.exists())
            .or_else(|| config.primary_model_path.clone().filter(|p| p.exists())),
    }
}

/// Terminate a process by PID cleanly across Windows and Unix.
pub fn terminate_pid(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

/// Check whether a process with `pid` is currently alive according to `sysinfo`.
pub fn is_pid_alive(pid: u32) -> bool {
    let mut sys = sysinfo::System::new();
    let target = sysinfo::Pid::from_u32(pid);
    sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[target]), true);
    sys.process(target).is_some()
}

/// Inspect current daemon status without spawning anything.
pub fn daemon_status(config: &TsugiConfig) -> DaemonStatusReport {
    if let Some(ref url) = config.llama_server_url
        && crate::config::is_llama_server_running(Some(url)) {
            return DaemonStatusReport {
                running: true,
                healthy: true,
                state: None,
                endpoint: Some(url.clone()),
            };
        }

    if let Some(state) = read_daemon_state() {
        let (tcp_open, healthy) = probe_server_health(state.port);
        if tcp_open {
            return DaemonStatusReport {
                running: true,
                healthy,
                endpoint: Some(format!("http://127.0.0.1:{}", state.port)),
                state: Some(state),
            };
        }
    }

    let (tcp_open, healthy) = probe_server_health(config.daemon_port);
    if tcp_open {
        return DaemonStatusReport {
            running: true,
            healthy,
            state: None,
            endpoint: Some(format!("http://127.0.0.1:{}", config.daemon_port)),
        };
    }

    DaemonStatusReport {
        running: false,
        healthy: false,
        state: None,
        endpoint: None,
    }
}

/// Stop the auto-managed `llama-server` daemon if running.
pub fn stop_daemon() -> Result<bool, TsugiError> {
    let Some(state) = read_daemon_state() else {
        return Ok(false);
    };
    let stopped = terminate_pid(state.pid);
    let _ = fs::remove_file(daemon_state_path());
    Ok(stopped)
}

/// Ensure a warm, CPU-tuned `llama-server` daemon is running and return its base URL.
/// Returns `Ok(None)` if `llama-server` or no GGUF model is installed (allowing `llama-cli` fallback).
pub fn ensure_daemon_ready(config: &TsugiConfig) -> Result<Option<String>, TsugiError> {
    // 1. Respect explicit user-configured endpoint
    if let Some(ref url) = config.llama_server_url
        && crate::config::is_llama_server_running(Some(url)) {
            return Ok(Some(url.trim_end_matches('/').to_string()));
        }

    let desired_tier = select_model_tier(config);
    let Some(model_path) = resolve_model_for_tier(config, desired_tier) else {
        return Ok(None);
    };
    let ctx_size = resolve_inference_budgets(&InferenceRoute::Local1_5B, config).context_tokens;

    // Fast path: healthy daemon already matches desired model and context size
    if let Some(state) = read_daemon_state() {
        let (tcp_open, healthy) = probe_server_health(state.port);
        if tcp_open && healthy && daemon_state_matches(&state, &model_path, ctx_size) {
            touch_daemon_activity();
            return Ok(Some(format!("http://127.0.0.1:{}", state.port)));
        }
    }

    // Acquire spawn lock to serialize daemon startup across parallel CLI calls
    let _lock = acquire_spawn_lock()?;

    // Re-check inside lock
    if let Some(state) = read_daemon_state() {
        let (tcp_open, healthy) = probe_server_health(state.port);
        if tcp_open && healthy {
            if daemon_state_matches(&state, &model_path, ctx_size) {
                touch_daemon_activity();
                return Ok(Some(format!("http://127.0.0.1:{}", state.port)));
            }
            // Memory tier or context size shifted -> recycle daemon with updated config
            info!(
                "Recycling daemon due to model tier or context size change (tier={:?}, ctx={ctx_size})",
                desired_tier
            );
            terminate_pid(state.pid);
            let _ = fs::remove_file(daemon_state_path());
        } else if is_pid_alive(state.pid) {
            terminate_pid(state.pid);
            let _ = fs::remove_file(daemon_state_path());
        } else {
            let _ = fs::remove_file(daemon_state_path());
        }
    }

    let Ok(server_bin) = find_llama_server_with_config(Some(config)) else {
        debug!("llama-server binary not found; falling back to llama-cli");
        return Ok(None);
    };

    let port = pick_available_port(config.daemon_port);
    let caps = detect_server_capabilities(&server_bin);
    let threads = config.n_threads.max(1);

    let mut cmd = Command::new(&server_bin);
    cmd.arg("-m")
        .arg(&model_path)
        .arg("-c")
        .arg(ctx_size.to_string())
        .arg("-t")
        .arg(threads.to_string())
        .arg("--host")
        .arg("127.0.0.1")
        .arg("--port")
        .arg(port.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    // Dedicate full ctx_size to a single request slot (avoid 4-slot KV splitting)
    if caps.parallel {
        cmd.arg("--parallel").arg("1");
    }

    // Keep mmap active (default) on 8 GB laptops; quantize KV cache if supported
    if config.enable_kv_cache_quant && caps.kv_cache_type {
        cmd.arg("--cache-type-k")
            .arg("q8_0")
            .arg("--cache-type-v")
            .arg("q8_0");
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        const DETACHED_PROCESS: u32 = 0x00000008;
        cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }

    let mut child = cmd.spawn().map_err(|e| {
        TsugiError::InferenceError(format!("Failed to spawn llama-server daemon: {e}"))
    })?;
    let pid = child.id();

    let start = Instant::now();
    let max_wait = Duration::from_secs(25);
    let mut ready = false;
    while start.elapsed() < max_wait {
        if let Ok(Some(status)) = child.try_wait() {
            warn!("llama-server exited prematurely during startup: {status}");
            return Ok(None);
        }
        let (_, healthy) = probe_server_health(port);
        if healthy {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    if !ready {
        let _ = child.kill();
        let _ = child.wait();
        warn!("Timed out waiting for llama-server /health on port {port}");
        return Ok(None);
    }

    let now = unix_now();
    let state = DaemonState {
        pid,
        port,
        model_path,
        tier: desired_tier,
        started_at_unix: now,
        last_active_unix: now,
        ctx_size: Some(ctx_size),
    };
    write_daemon_state(&state)?;

    spawn_idle_watchdog(pid, config.daemon_idle_timeout_secs.max(30));
    info!("Started CPU-tuned llama-server daemon (pid={pid}, port={port}, threads={threads})");

    Ok(Some(format!("http://127.0.0.1:{port}")))
}

fn spawn_idle_watchdog(server_pid: u32, idle_secs: u64) {
    if cfg!(test) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let exe_name = exe
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();
    if !exe_name.contains("tsugi") {
        return;
    }

    let mut cmd = Command::new(exe);
    cmd.args([
        "daemon-watchdog",
        "--pid",
        &server_pid.to_string(),
        "--idle-secs",
        &idle_secs.to_string(),
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        const DETACHED_PROCESS: u32 = 0x00000008;
        cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }

    let _ = cmd.spawn();
}

/// Blocking idle-watchdog loop executed by the hidden `tsugi daemon-watchdog` command.
pub fn run_idle_watchdog(server_pid: u32, idle_secs: u64) {
    loop {
        std::thread::sleep(Duration::from_secs(15));
        if !is_pid_alive(server_pid) {
            if let Some(state) = read_daemon_state()
                && state.pid == server_pid {
                    let _ = fs::remove_file(daemon_state_path());
                }
            break;
        }
        if let Some(state) = read_daemon_state() {
            if state.pid != server_pid {
                break;
            }
            let idle = unix_now().saturating_sub(state.last_active_unix);
            if idle >= idle_secs {
                info!("Daemon idle for {idle}s (>= {idle_secs}s); shutting down pid {server_pid}");
                terminate_pid(server_pid);
                let _ = fs::remove_file(daemon_state_path());
                break;
            }
        } else {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_resolve_model_for_tier_falls_back_cleanly() {
        let tmp = TempDir::new().unwrap();
        let primary = tmp.path().join("primary.gguf");
        let fallback = tmp.path().join("fallback.gguf");
        fs::write(&primary, "primary").unwrap();
        fs::write(&fallback, "fallback").unwrap();

        let mut cfg = TsugiConfig {
            primary_model_path: Some(primary.clone()),
            fallback_model_path: Some(fallback.clone()),
            ..Default::default()
        };

        assert_eq!(
            resolve_model_for_tier(&cfg, ModelTier::Primary),
            Some(primary.clone())
        );
        assert_eq!(
            resolve_model_for_tier(&cfg, ModelTier::Fallback),
            Some(fallback)
        );

        // When fallback file is missing, Fallback tier gracefully resolves to primary
        cfg.fallback_model_path = Some(tmp.path().join("missing.gguf"));
        assert_eq!(
            resolve_model_for_tier(&cfg, ModelTier::Fallback),
            Some(primary)
        );
    }

    #[test]
    fn test_daemon_state_serialization_roundtrip() {
        let state = DaemonState {
            pid: 4242,
            port: 8089,
            model_path: PathBuf::from("tsugi-1.5b-q4_k_m.gguf"),
            tier: ModelTier::Primary,
            started_at_unix: 1000,
            last_active_unix: 1050,
            ctx_size: Some(8192),
        };
        let json = serde_json::to_string(&state).unwrap();
        let parsed: DaemonState = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.pid, 4242);
        assert_eq!(parsed.port, 8089);
        assert_eq!(parsed.tier, ModelTier::Primary);
        assert_eq!(parsed.ctx_size, Some(8192));
    }

    #[test]
    fn test_daemon_state_serde_backwards_compatibility_missing_ctx_size() {
        let legacy_json = r#"{
            "pid": 1234,
            "port": 8089,
            "model_path": "tsugi-1.5b.gguf",
            "tier": "Primary",
            "started_at_unix": 100,
            "last_active_unix": 200
        }"#;
        let parsed: DaemonState = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.pid, 1234);
        assert_eq!(parsed.ctx_size, None);
    }

    #[test]
    fn test_daemon_state_context_mismatch_detection() {
        let model = PathBuf::from("model.gguf");
        let other_model = PathBuf::from("other.gguf");

        let legacy_state = DaemonState {
            pid: 1,
            port: 8089,
            model_path: model.clone(),
            tier: ModelTier::Primary,
            started_at_unix: 1,
            last_active_unix: 1,
            ctx_size: None,
        };
        // Legacy daemon.json without ctx_size matches default 2048, mismatches higher ctx
        assert!(daemon_state_matches(&legacy_state, &model, 2048));
        assert!(!daemon_state_matches(&legacy_state, &model, 8192));
        assert!(!daemon_state_matches(&legacy_state, &other_model, 2048));

        let ctx_state = DaemonState {
            ctx_size: Some(2048),
            ..legacy_state.clone()
        };
        assert!(daemon_state_matches(&ctx_state, &model, 2048));
        assert!(!daemon_state_matches(&ctx_state, &model, 16384));

        let large_ctx_state = DaemonState {
            ctx_size: Some(16384),
            ..legacy_state
        };
        assert!(daemon_state_matches(&large_ctx_state, &model, 16384));
        assert!(!daemon_state_matches(&large_ctx_state, &model, 2048));
    }

    #[test]
    fn test_pick_available_port_returns_valid_port() {
        let port = pick_available_port(8089);
        assert!(port > 0);
    }
}
