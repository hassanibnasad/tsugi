//! # Configuration Management
//!
//! Handles loading and saving tsugi configuration from `~/.tsugi/config.json`.

use std::path::PathBuf;

use tracing::info;

use crate::types::{BackendProtocol, EscalatedEndpoint, TsugiConfig, TsugiError};

/// Default configuration directory.
pub fn config_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".tsugi")
}

/// Default model storage directory.
pub fn models_dir() -> PathBuf {
    config_dir().join("models")
}

/// Default binary directory for tsugi-managed executables (e.g. llama-cli).
pub fn bin_dir() -> PathBuf {
    config_dir().join("bin")
}

/// Default stock model download URL (official Qwen2.5-Coder-1.5B-Instruct GGUF).
pub const DEFAULT_STOCK_MODEL_URL: &str =
    "https://huggingface.co/Qwen/Qwen2.5-Coder-1.5B-Instruct-GGUF/resolve/main/qwen2.5-coder-1.5b-instruct-q4_k_m.gguf";

/// Default stock model filename.
pub const DEFAULT_STOCK_MODEL_FILENAME: &str =
    "qwen2.5-coder-1.5b-instruct-q4_k_m.gguf";

/// Verified SHA-256 for the official Qwen2.5-Coder-1.5B-Instruct GGUF q4_k_m.
pub const DEFAULT_STOCK_MODEL_SHA256: &str =
    "cc324af070c2ecbfd324a30884d2f951a7ff756aba85cb811a6ec436933bb046";

/// Swappable custom fine-tuned model URL constant.
pub const CUSTOM_FINETUNE_MODEL_URL: &str =
    "https://huggingface.co/hassanibnasad/tsugi-1.5b/resolve/main/tsugi-1.5b-q8_0.gguf";

/// Default fine-tuned model filename.
pub const CUSTOM_FINETUNE_MODEL_FILENAME: &str = "tsugi-1.5b-q8_0.gguf";

/// Verified SHA-256 for the published v2.1 fine-tuned GGUF on `hassanibnasad/tsugi-1.5b`
/// (100.0% held-out, 93.3% OOD, 100.0% zero data loss & sandbox exec).
pub const CUSTOM_FINETUNE_MODEL_SHA256: Option<&str> = Some("e2c8420327b1bc691e908e7497facff3aa82f664d6e9a317698481dd1c806821");

/// Default low-memory fallback model URL (Qwen3-0.6B Q4_K_M, ~397 MB).
pub const DEFAULT_FALLBACK_MODEL_URL: &str =
    "https://huggingface.co/unsloth/Qwen3-0.6B-GGUF/resolve/main/Qwen3-0.6B-Q4_K_M.gguf";

/// Default low-memory fallback model filename.
pub const DEFAULT_FALLBACK_MODEL_FILENAME: &str = "Qwen3-0.6B-Q4_K_M.gguf";

/// Optional pinned SHA-256 for the low-memory fallback model (`None` defers to HTTP ETag check
/// unless pinned for air-gapped strict verification).
pub const DEFAULT_FALLBACK_MODEL_SHA256: Option<&str> = None;

/// Pinned stable release tag for llama.cpp pre-built binaries.
pub const LLAMA_CPP_RELEASE_TAG: &str = "b4800";

/// Information about the platform's llama.cpp release archive.
pub struct LlamaReleaseInfo {
    pub url: String,
    pub archive_name: String,
    pub is_zip: bool,
    pub binary_name: &'static str,
    pub server_binary_name: &'static str,
    pub expected_sha256: Option<&'static str>,
}

/// Determine the download URL and archive type for the host platform.
pub fn get_llama_release_info(tag: &str) -> Option<LlamaReleaseInfo> {
    if cfg!(target_os = "windows") && cfg!(target_arch = "x86_64") {
        let archive_name = format!("llama-{tag}-bin-win-cpu-x64.zip");
        let url = format!("https://github.com/ggml-org/llama.cpp/releases/download/{tag}/{archive_name}");
        Some(LlamaReleaseInfo {
            url,
            archive_name,
            is_zip: true,
            binary_name: "llama-cli.exe",
            server_binary_name: "llama-server.exe",
            expected_sha256: None,
        })
    } else if cfg!(target_os = "linux") && cfg!(target_arch = "x86_64") {
        let archive_name = format!("llama-{tag}-bin-ubuntu-x64.tar.gz");
        let url = format!("https://github.com/ggml-org/llama.cpp/releases/download/{tag}/{archive_name}");
        Some(LlamaReleaseInfo {
            url,
            archive_name,
            is_zip: false,
            binary_name: "llama-cli",
            server_binary_name: "llama-server",
            expected_sha256: None,
        })
    } else if cfg!(target_os = "macos") && cfg!(target_arch = "aarch64") {
        let archive_name = format!("llama-{tag}-bin-macos-arm64.tar.gz");
        let url = format!("https://github.com/ggml-org/llama.cpp/releases/download/{tag}/{archive_name}");
        Some(LlamaReleaseInfo {
            url,
            archive_name,
            is_zip: false,
            binary_name: "llama-cli",
            server_binary_name: "llama-server",
            expected_sha256: None,
        })
    } else if cfg!(target_os = "macos") && cfg!(target_arch = "x86_64") {
        let archive_name = format!("llama-{tag}-bin-macos-x64.tar.gz");
        let url = format!("https://github.com/ggml-org/llama.cpp/releases/download/{tag}/{archive_name}");
        Some(LlamaReleaseInfo {
            url,
            archive_name,
            is_zip: false,
            binary_name: "llama-cli",
            server_binary_name: "llama-server",
            expected_sha256: None,
        })
    } else {
        None
    }
}

/// Load configuration from disk, or create a default one if it doesn't exist.
pub fn load_config() -> Result<TsugiConfig, TsugiError> {
    let config_path = config_dir().join("config.json");

    if config_path.exists() {
        let content = std::fs::read_to_string(&config_path).map_err(|e| {
            TsugiError::ConfigError(format!("Failed to read config: {e}"))
        })?;
        let config: TsugiConfig = serde_json::from_str(&content).map_err(|e| {
            TsugiError::ConfigError(format!("Failed to parse config: {e}"))
        })?;
        Ok(config)
    } else {
        let config = TsugiConfig::default();
        save_config(&config)?;
        Ok(config)
    }
}

/// Save configuration to disk.
pub fn save_config(config: &TsugiConfig) -> Result<(), TsugiError> {
    let dir = config_dir();
    std::fs::create_dir_all(&dir).map_err(|e| {
        TsugiError::ConfigError(format!("Failed to create config directory: {e}"))
    })?;

    let config_path = dir.join("config.json");
    let content = serde_json::to_string_pretty(config).map_err(|e| {
        TsugiError::ConfigError(format!("Failed to serialize config: {e}"))
    })?;
    std::fs::write(&config_path, content).map_err(|e| {
        TsugiError::ConfigError(format!("Failed to write config: {e}"))
    })?;

    info!("Configuration saved to: {}", config_path.display());
    Ok(())
}

/// Default environment variable name holding an API key for the given protocol.
pub fn default_api_key_env(protocol: BackendProtocol) -> &'static str {
    match protocol {
        BackendProtocol::Anthropic => "ANTHROPIC_API_KEY",
        BackendProtocol::Gemini => "GEMINI_API_KEY",
        BackendProtocol::OpenAiCompatible => "OPENAI_API_KEY",
    }
}

fn non_empty_trimmed(val: Option<&str>) -> Option<String> {
    val.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn read_non_empty_env(var_name: Option<&str>) -> Option<String> {
    let name = var_name.map(str::trim).filter(|s| !s.is_empty())?;
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Resolve the API key for an escalated endpoint following `SPEC.md` §2.1 precedence:
///
/// 1. For merge-escalated target (`merge_api_base` set / `source_is_merge_config == true`):
///    `config.merge_api_key` -> `env::var(config.merge_api_key_env)` ->
///    `env::var(config.openai_api_key_env)` -> protocol default env var
///    (`ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `OPENAI_API_KEY`).
/// 2. For `openai_api_base` target (`source_is_merge_config == false`):
///    `env::var(config.openai_api_key_env)` -> protocol default env var ->
///    `config.merge_api_key` (only if `merge_api_base` is unset).
pub fn resolve_api_key(config: &TsugiConfig, endpoint: &EscalatedEndpoint) -> Option<String> {
    let proto_default_env = default_api_key_env(endpoint.protocol);

    if endpoint.source_is_merge_config {
        non_empty_trimmed(endpoint.inline_api_key.as_deref())
            .or_else(|| non_empty_trimmed(config.merge_api_key.as_deref()))
            .or_else(|| read_non_empty_env(endpoint.api_key_env.as_deref()))
            .or_else(|| read_non_empty_env(config.merge_api_key_env.as_deref()))
            .or_else(|| read_non_empty_env(config.openai_api_key_env.as_deref()))
            .or_else(|| read_non_empty_env(Some(proto_default_env)))
    } else {
        let merge_base_unset = config
            .merge_api_base
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none();

        read_non_empty_env(endpoint.api_key_env.as_deref())
            .or_else(|| read_non_empty_env(config.openai_api_key_env.as_deref()))
            .or_else(|| read_non_empty_env(Some(proto_default_env)))
            .or_else(|| {
                if merge_base_unset {
                    non_empty_trimmed(config.merge_api_key.as_deref())
                } else {
                    None
                }
            })
    }
}

/// Check if a local llama-server instance is actively listening.
/// Returns false immediately if no URL is explicitly configured.
pub fn is_llama_server_running(url: Option<&str>) -> bool {
    use std::net::ToSocketAddrs;

    let url_str = match url {
        Some(u) if !u.trim().is_empty() => u.trim(),
        _ => return false,
    };
    let trimmed = url_str.trim_start_matches("http://").trim_start_matches("https://");
    let host_port = match trimmed.split('/').next() {
        Some(hp) if !hp.is_empty() => hp,
        _ => return false,
    };
    if let Ok(addrs) = host_port.to_socket_addrs() {
        for addr in addrs {
            if std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(150)).is_ok() {
                return true;
            }
        }
    }
    false
}

/// Check if the required model files exist and the tool is ready to use.
pub fn check_setup() -> SetupStatus {
    let config = match load_config() {
        Ok(c) => c,
        Err(_) => return SetupStatus::NoConfig,
    };

    let server_active = is_llama_server_running(config.llama_server_url.as_deref())
        || crate::daemon::daemon_status(&config).healthy
        || is_llama_server_running(Some(&format!("http://127.0.0.1:{}", config.daemon_port)));

    let has_openai_endpoint = config
        .openai_api_base
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);

    let has_primary = config
        .primary_model_path
        .as_ref()
        .map(|p| p.exists())
        .unwrap_or(false);

    let has_fallback = config
        .fallback_model_path
        .as_ref()
        .map(|p| p.exists())
        .unwrap_or(false);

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

/// The current setup status of the tool.
#[derive(Debug)]
pub enum SetupStatus {
    /// Everything is configured and ready.
    Ready {
        primary_model: Option<PathBuf>,
        fallback_model: Option<PathBuf>,
        has_llama_cli: bool,
        has_llama_server: bool,
        server_endpoint: Option<String>,
    },
    /// No configuration file found.
    NoConfig,
    /// Model files not found.
    MissingModel,
    /// llama-cli not found on PATH.
    MissingLlamaCli,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_finetuned_model_constants_point_to_live_hf_release() {
        assert!(CUSTOM_FINETUNE_MODEL_URL.starts_with("https://huggingface.co/hassanibnasad/tsugi-1.5b/"));
        assert!(CUSTOM_FINETUNE_MODEL_URL.ends_with(CUSTOM_FINETUNE_MODEL_FILENAME));
        let sha = CUSTOM_FINETUNE_MODEL_SHA256.expect("fine-tuned model SHA-256 should be pinned");
        assert_eq!(sha.len(), 64);
        assert!(sha.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
        assert_eq!(DEFAULT_STOCK_MODEL_SHA256.len(), 64);
    }

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn test_resolve_api_key_merge_precedence() {
        let _guard = ENV_LOCK.lock().unwrap();
        let merge_env = "TSUGI_TEST_MERGE_ENV_KEY_1";
        let openai_env = "TSUGI_TEST_OPENAI_ENV_KEY_1";
        unsafe {
            std::env::set_var(merge_env, "from-merge-env");
            std::env::set_var(openai_env, "from-openai-env");
            std::env::set_var("ANTHROPIC_API_KEY", "from-anthropic-default");
        }

        let mut cfg = TsugiConfig {
            merge_api_base: Some("https://api.anthropic.com".to_string()),
            merge_api_key: Some("from-inline-merge-key".to_string()),
            merge_api_key_env: Some(merge_env.to_string()),
            openai_api_key_env: Some(openai_env.to_string()),
            ..Default::default()
        };

        let mut endpoint = EscalatedEndpoint {
            base_url: "https://api.anthropic.com".to_string(),
            model: "claude-sonnet-4-20250514".to_string(),
            protocol: BackendProtocol::Anthropic,
            api_key_env: cfg.merge_api_key_env.clone(),
            inline_api_key: cfg.merge_api_key.clone(),
            context_tokens: 32768,
            generation_tokens: 4096,
            max_agent_steps: 12,
            source_is_merge_config: true,
        };

        // 1. Inline merge_api_key wins
        assert_eq!(
            resolve_api_key(&cfg, &endpoint).as_deref(),
            Some("from-inline-merge-key")
        );

        // 2. Next: merge_api_key_env
        cfg.merge_api_key = None;
        endpoint.inline_api_key = None;
        assert_eq!(
            resolve_api_key(&cfg, &endpoint).as_deref(),
            Some("from-merge-env")
        );

        // 3. Next: openai_api_key_env
        cfg.merge_api_key_env = None;
        endpoint.api_key_env = None;
        assert_eq!(
            resolve_api_key(&cfg, &endpoint).as_deref(),
            Some("from-openai-env")
        );

        // 4. Next: protocol default env var (ANTHROPIC_API_KEY)
        cfg.openai_api_key_env = None;
        assert_eq!(
            resolve_api_key(&cfg, &endpoint).as_deref(),
            Some("from-anthropic-default")
        );

        unsafe {
            std::env::remove_var(merge_env);
            std::env::remove_var(openai_env);
            std::env::remove_var("ANTHROPIC_API_KEY");
        }
    }

    #[test]
    fn test_resolve_api_key_openai_target_precedence() {
        let _guard = ENV_LOCK.lock().unwrap();
        let openai_env = "TSUGI_TEST_OPENAI_ENV_KEY_2";
        unsafe {
            std::env::set_var(openai_env, "from-openai-env");
            std::env::set_var("OPENAI_API_KEY", "from-openai-default");
        }

        let mut cfg = TsugiConfig {
            openai_api_base: Some("https://api.openai.com/v1".to_string()),
            openai_api_key_env: Some(openai_env.to_string()),
            merge_api_key: Some("from-inline-merge-key".to_string()),
            ..Default::default()
        };

        let mut endpoint = EscalatedEndpoint {
            base_url: "https://api.openai.com/v1".to_string(),
            model: "gpt-4o".to_string(),
            protocol: BackendProtocol::OpenAiCompatible,
            api_key_env: cfg.openai_api_key_env.clone(),
            inline_api_key: None,
            context_tokens: 32768,
            generation_tokens: 4096,
            max_agent_steps: 12,
            source_is_merge_config: false,
        };

        // 1. openai_api_key_env
        assert_eq!(
            resolve_api_key(&cfg, &endpoint).as_deref(),
            Some("from-openai-env")
        );

        // 2. protocol default OPENAI_API_KEY
        cfg.openai_api_key_env = None;
        endpoint.api_key_env = None;
        assert_eq!(
            resolve_api_key(&cfg, &endpoint).as_deref(),
            Some("from-openai-default")
        );

        // 3. merge_api_key fallback ONLY when merge_api_base is unset
        unsafe {
            std::env::remove_var("OPENAI_API_KEY");
        }
        assert_eq!(
            resolve_api_key(&cfg, &endpoint).as_deref(),
            Some("from-inline-merge-key")
        );

        // When merge_api_base IS set, openai target must NOT borrow merge_api_key
        cfg.merge_api_base = Some("https://api.anthropic.com".to_string());
        assert_eq!(resolve_api_key(&cfg, &endpoint), None);

        unsafe {
            std::env::remove_var(openai_env);
        }
    }
}
