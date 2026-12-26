//! # Inference Router, Readiness & Redacted HTTP Transport
//!
//! Centralizes hybrid escalation routing + fallback policy, local runtime readiness,
//! shared `reqwest` HTTP client construction, secret redaction, binary capability caching,
//! and redacted escalation status reporting.
//!
//! Keeping these rules in one module breaks the mutual dependency cycle between
//! `config`, `daemon`, `engine`, and `backend_client`.

use std::net::ToSocketAddrs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use tracing::warn;

use crate::config::{SetupStatus, load_config, merge_api_key_is_set, non_empty_trimmed};
use crate::types::{
    BackendProtocol, EscalatedEndpoint, EscalationTaskKind, InferenceRoute, RepoState, TsugiConfig,
    TsugiError,
};

/// Non-secret summary of hybrid escalation configuration for CLI/REPL status display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EscalationStatusSummary {
    pub configured: bool,
    pub base_url: Option<String>,
    pub protocol: Option<BackendProtocol>,
    pub protocol_inferred: bool,
    pub model: Option<String>,
    pub api_key_set: bool,
    pub api_key_env: Option<String>,
}

/// Canonical default model identifier when a user configures a base URL without an explicit model.
pub fn default_model_for_protocol(protocol: BackendProtocol) -> &'static str {
    match protocol {
        BackendProtocol::OpenAiCompatible => "qwen2.5-coder:7b",
        BackendProtocol::Anthropic => "claude-sonnet-4-20250514",
        BackendProtocol::Gemini => "gemini-2.5-pro",
    }
}

/// Describe active hybrid escalation configuration without ever exposing raw API keys.
pub fn describe_escalation_status(config: &TsugiConfig) -> EscalationStatusSummary {
    let base_url = non_empty_trimmed(config.merge_api_base.as_deref());
    let (configured, protocol, protocol_inferred, model) = if let Some(ref base) = base_url {
        let inferred = config.merge_protocol.is_none();
        let proto = crate::backend_client::infer_protocol(base, config.merge_protocol);
        let model = non_empty_trimmed(config.merge_model.as_deref())
            .unwrap_or_else(|| default_model_for_protocol(proto).to_string());
        (true, Some(proto), inferred, Some(model))
    } else {
        let model = non_empty_trimmed(config.merge_model.as_deref());
        (false, config.merge_protocol, false, model)
    };

    EscalationStatusSummary {
        configured,
        base_url,
        protocol,
        protocol_inferred,
        model,
        api_key_set: merge_api_key_is_set(config),
        api_key_env: non_empty_trimmed(config.merge_api_key_env.as_deref()),
    }
}

/// Build a blocking HTTP client with explicit connect and total timeouts.
pub fn build_http_client(
    connect_timeout: Duration,
    timeout: Duration,
) -> Result<reqwest::blocking::Client, TsugiError> {
    reqwest::blocking::Client::builder()
        .connect_timeout(connect_timeout)
        .timeout(timeout)
        .build()
        .map_err(|e| TsugiError::InferenceError(format!("Failed to build HTTP client: {e}")))
}

/// Scrub secret tokens from an error/body string BEFORE truncating to 240 chars,
/// ensuring keys straddling the truncation boundary never leak a partial prefix.
pub fn redact_secret_text(text: &str, secret: Option<&str>) -> String {
    let trimmed = text.trim();
    let scrubbed = match secret.filter(|s| !s.is_empty()) {
        Some(key) => {
            let mut out = trimmed.replace(key, "[REDACTED]");
            let bearer = format!("Bearer {key}");
            if out.contains(&bearer) {
                out = out.replace(&bearer, "Bearer [REDACTED]");
            }
            let key_param = format!("key={key}");
            if out.contains(&key_param) {
                out = out.replace(&key_param, "key=[REDACTED]");
            }
            out
        }
        None => trimmed.to_string(),
    };
    scrubbed.chars().take(240).collect()
}

/// Check if a local llama-server instance is actively listening on the given URL.
/// Returns `false` immediately if no URL is explicitly configured.
pub fn is_llama_server_running(url: Option<&str>) -> bool {
    let url_str = match url {
        Some(u) if !u.trim().is_empty() => u.trim(),
        _ => return false,
    };
    let trimmed = url_str
        .trim_start_matches("http://")
        .trim_start_matches("https://");
    let host_port = match trimmed.split('/').next() {
        Some(hp) if !hp.is_empty() => hp,
        _ => return false,
    };
    if let Ok(addrs) = host_port.to_socket_addrs() {
        for addr in addrs {
            if std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(150)).is_ok() {
                return true;
            }
        }
    }
    false
}

/// Canonical check for whether the local 1.5B runtime can serve inference.
/// Requires either a live server/healthy daemon OR an existing model file paired with
/// an installed `llama-server` or `llama-cli` binary.
pub fn is_local_1_5b_ready(config: &TsugiConfig) -> bool {
    if is_llama_server_running(config.llama_server_url.as_deref()) {
        return true;
    }
    if crate::daemon::daemon_status(config).healthy {
        return true;
    }
    let has_local_model = config
        .primary_model_path
        .as_ref()
        .is_some_and(|p| p.exists())
        || config
            .fallback_model_path
            .as_ref()
            .is_some_and(|p| p.exists());
    has_local_model
        && (crate::engine::find_llama_server_with_config(Some(config)).is_ok()
            || crate::engine::find_llama_cli_with_config(Some(config)).is_ok())
}

/// Check whether inference is ready using the supplied `config` directly
/// (without re-reading `config.json` from disk).
pub fn is_backend_ready(config: &TsugiConfig) -> bool {
    let has_openai = non_empty_trimmed(config.openai_api_base.as_deref()).is_some();
    has_openai || is_local_1_5b_ready(config)
}

/// Check if the required model files / binaries exist on disk and tsugi is ready to use.
pub fn check_setup() -> SetupStatus {
    let config = match load_config() {
        Ok(c) => c,
        Err(_) => return SetupStatus::NoConfig,
    };

    let server_active = is_llama_server_running(config.llama_server_url.as_deref())
        || crate::daemon::daemon_status(&config).healthy
        || is_llama_server_running(Some(&format!("http://127.0.0.1:{}", config.daemon_port)));

    let has_openai_endpoint = non_empty_trimmed(config.openai_api_base.as_deref()).is_some();
    let has_primary = config.primary_model_path.as_ref().is_some_and(|p| p.exists());
    let has_fallback = config.fallback_model_path.as_ref().is_some_and(|p| p.exists());
    let has_llama_cli = crate::engine::find_llama_cli_with_config(Some(&config)).is_ok();
    let has_llama_server = crate::engine::find_llama_server_with_config(Some(&config)).is_ok();
    let has_any_model = has_primary || has_fallback;

    if server_active || has_openai_endpoint || (has_any_model && (has_llama_server || has_llama_cli)) {
        SetupStatus::Ready {
            primary_model: config.primary_model_path.clone(),
            fallback_model: config.fallback_model_path.clone(),
            has_llama_cli,
            has_llama_server,
            server_endpoint: if server_active {
                config
                    .llama_server_url
                    .clone()
                    .or_else(|| crate::daemon::daemon_status(&config).endpoint)
                    .or_else(|| Some(format!("http://127.0.0.1:{}", config.daemon_port)))
            } else {
                config.openai_api_base.clone()
            },
        }
    } else if has_any_model && !has_llama_cli && !has_llama_server {
        SetupStatus::MissingLlamaCli
    } else {
        SetupStatus::MissingModel
    }
}

/// Route a task between the configured escalated endpoint and the local 1.5B runtime,
/// enforcing one unified fallback policy across every caller (`engine`, `explain`,
/// `split_inference`, and `merge_resolver`).
pub(crate) fn execute_with_escalation_fallback<T, EF, LF>(
    task: EscalationTaskKind,
    state: &RepoState,
    config: &TsugiConfig,
    run_escalated: EF,
    run_local: LF,
) -> Result<T, TsugiError>
where
    EF: FnOnce(&EscalatedEndpoint) -> Result<T, TsugiError>,
    LF: FnOnce() -> Result<T, TsugiError>,
{
    match crate::backend_client::select_inference_route(task, state, config) {
        InferenceRoute::Escalated(endpoint) => match run_escalated(&endpoint) {
            Ok(val) => Ok(val),
            Err(e) => {
                if config.escalation_fallback_to_local
                    && task != EscalationTaskKind::FailedVerificationRepair
                    && is_local_1_5b_ready(config)
                {
                    warn!("Escalated {task:?} failed ({e}); falling back to local 1.5B");
                    run_local()
                } else {
                    Err(e)
                }
            }
        },
        InferenceRoute::Local1_5B => run_local(),
    }
}

/// Cache binary `--help` capability probing keyed by resolved executable path.
pub(crate) fn cache_binary_probe<T: Copy>(
    cache: &OnceLock<Mutex<Option<(PathBuf, T)>>>,
    bin: &Path,
    probe: impl FnOnce() -> T,
) -> T {
    let slot = cache.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = slot.lock()
        && let Some((ref cached_path, caps)) = *guard
        && cached_path == bin
    {
        return caps;
    }

    let caps = probe();
    if let Ok(mut guard) = slot.lock() {
        *guard = Some((bin.to_path_buf(), caps));
    }
    caps
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::empty_probe_state;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::TempDir;

    #[test]
    fn test_redact_secret_text_scrubs_before_truncation() {
        let secret = "sk-ant-super-secret-0123456789abcdefghijklmnopqrstuvwxyz";
        let prefix = "x".repeat(230);
        let raw = format!("{prefix} Bearer {secret} trailing");
        let redacted = redact_secret_text(&raw, Some(secret));
        assert!(!redacted.contains("sk-ant-"));
        assert!(!redacted.contains(secret));
        assert_eq!(redacted.chars().count(), 240);

        let gemini_err = format!("HTTP 400 at https://example.com?key={secret}");
        let redacted_gemini = redact_secret_text(&gemini_err, Some(secret));
        assert!(redacted_gemini.contains("key=[REDACTED]"));
        assert!(!redacted_gemini.contains(secret));
    }

    #[test]
    fn test_is_local_1_5b_ready_requires_binary_when_server_stopped() {
        let tmp = TempDir::new().unwrap();
        let model_file = tmp.path().join("model.gguf");
        std::fs::write(&model_file, b"weights").unwrap();

        let cfg = TsugiConfig {
            primary_model_path: Some(model_file),
            fallback_model_path: None,
            llama_server_url: None,
            llama_cli_path: Some(tmp.path().join("nonexistent-llama-cli")),
            ..Default::default()
        };
        // Even with a model file on disk, readiness is false if neither server nor binary is usable
        // (unless a global llama-cli/llama-server exists on PATH in the host environment).
        let has_host_bin = crate::engine::find_llama_server_with_config(Some(&cfg)).is_ok()
            || crate::engine::find_llama_cli_with_config(Some(&cfg)).is_ok();
        assert_eq!(is_local_1_5b_ready(&cfg), has_host_bin);
    }

    #[test]
    fn test_execute_with_escalation_fallback_respects_policy() {
        let state = empty_probe_state();
        let cfg_no_fallback = TsugiConfig {
            openai_api_base: Some("http://127.0.0.1:9999/v1".to_string()),
            escalation_fallback_to_local: false,
            ..Default::default()
        };

        let local_calls = AtomicUsize::new(0);
        let res: Result<&str, TsugiError> = execute_with_escalation_fallback(
            EscalationTaskKind::AgentPlanning,
            &state,
            &cfg_no_fallback,
            |_| Err(TsugiError::InferenceError("boom".into())),
            || {
                local_calls.fetch_add(1, Ordering::SeqCst);
                Ok("local")
            },
        );
        assert!(res.is_err());
        assert_eq!(local_calls.load(Ordering::SeqCst), 0);

        // Repair task never falls back to local 1.5B even when flag is true
        let cfg_with_fallback = TsugiConfig {
            merge_api_base: Some("http://127.0.0.1:9999/v1".to_string()),
            escalation_fallback_to_local: true,
            ..Default::default()
        };
        let repair_res: Result<&str, TsugiError> = execute_with_escalation_fallback(
            EscalationTaskKind::FailedVerificationRepair,
            &state,
            &cfg_with_fallback,
            |_| Err(TsugiError::InferenceError("boom".into())),
            || {
                local_calls.fetch_add(1, Ordering::SeqCst);
                Ok("local")
            },
        );
        assert!(repair_res.is_err());
        assert_eq!(local_calls.load(Ordering::SeqCst), 0);

        // Local-only route invokes local directly without touching escalated closure
        let local_only = TsugiConfig::default();
        let res_local = execute_with_escalation_fallback(
            EscalationTaskKind::SimpleGitOrDiagnose,
            &state,
            &local_only,
            |_| panic!("should not escalate"),
            || Ok("from-local"),
        )
        .unwrap();
        assert_eq!(res_local, "from-local");
    }

    #[test]
    fn test_describe_escalation_status_redacts_secret_key() {
        let cfg = TsugiConfig {
            merge_api_base: Some("https://api.anthropic.com".to_string()),
            merge_api_key: Some("sk-ant-secret".to_string()),
            merge_api_key_env: Some("MY_KEY".to_string()),
            ..Default::default()
        };
        let summary = describe_escalation_status(&cfg);
        assert!(summary.configured);
        assert_eq!(summary.protocol, Some(BackendProtocol::Anthropic));
        assert!(summary.protocol_inferred);
        assert_eq!(summary.model.as_deref(), Some("claude-sonnet-4-20250514"));
        assert!(summary.api_key_set);
        assert_eq!(summary.api_key_env.as_deref(), Some("MY_KEY"));
    }
}
