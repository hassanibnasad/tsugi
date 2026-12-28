//! # tsugi CLI — Enterprise-Grade Terminal Git Assistant
//!
//! ## Usage
//!
//! ```bash
//! # Diagnose and fix the current Git issue
//! tsugi fix "I messed up my rebase"
//! tsugi fix                          # Auto-detect from repo state
//!
//! # Undo the last tsugi operation
//! tsugi undo
//!
//! # View operation history
//! tsugi history
//!
//! # Diagnose without executing (dry run)
//! tsugi diagnose
//!
//! # Setup and configuration
//! tsugi setup
//! tsugi status
//! ```

use std::path::{Path, PathBuf};
use std::process;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use colored::Colorize;
use tracing_subscriber::{fmt, EnvFilter};

mod conflict_ui;
mod downloader;
mod guard;
mod pr_check;
mod recover;
mod repl;
mod setup;
mod shell;
mod spinner;
mod split_ui;
mod workflow;

use tsugi_core::{
    backend_client::{infer_protocol, probe_escalated_endpoint},
    config::{check_setup, load_config, save_config, SetupStatus},
    formatter,
    types::{BackendProtocol, RiskTier, TsugiConfig},
    TsugiEngine,
};

#[derive(Parser)]
#[command(
    name = "tsugi",
    version,
    about = "次 tsugi — Enterprise-grade terminal Git assistant powered by local AI",
    long_about = "tsugi diagnoses and resolves Git issues using a combination of deterministic \
                  pattern matching and a fine-tuned local language model. It runs entirely on \
                  your machine — no API keys, no cloud, no data leaves your laptop.",
    after_help = "EXAMPLES:\n  \
                  tsugi fix \"I messed up my rebase\"\n  \
                  tsugi fix\n  \
                  tsugi undo\n  \
                  tsugi diagnose\n  \
                  tsugi history"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    /// Enable verbose debug logging
    #[arg(short, long, global = true)]
    verbose: bool,

    /// Specify the repository path (defaults to current directory)
    #[arg(short = 'C', long, global = true)]
    repo: Option<PathBuf>,

    /// Skip confirmation prompts for safe/read-only steps (does NOT skip dangerous/history-rewrite
    /// prompts unless `--force-dangerous` is also set)
    #[arg(long, global = true)]
    yes: bool,

    /// Allow `--yes` to also auto-confirm `MutatingDangerous` and `HistoryRewrite` plans
    #[arg(long, global = true)]
    force_dangerous: bool,

    /// Output in JSON format (for scripting/integration)
    #[arg(long, global = true)]
    json: bool,

    /// Opt in to escalated non-Git file edits & test/build verification for this invocation
    #[arg(long, global = true)]
    allow_edit: bool,
}

#[derive(Subcommand)]
enum Commands {
    /// Diagnose and fix the current Git issue
    Fix {
        /// Description of your Git issue (optional — tsugi auto-detects from repo state)
        #[arg(trailing_var_arg = true)]
        intent: Vec<String>,
    },

    /// Diagnose the current Git state without executing anything (dry run)
    Diagnose,

    /// Undo the last tsugi operation (restores pre-fix state)
    Undo,

    /// View tsugi operation history
    History {
        /// Maximum number of entries to show
        #[arg(short, long, default_value = "10")]
        limit: usize,
    },

    /// Check tsugi setup status
    Status,

    /// Automated zero-touch setup wizard
    Setup {
        /// Skip downloading model and llama-cli binaries (for offline / CI environments)
        #[arg(long)]
        skip_download: bool,

        /// Path to an existing local GGUF model file
        #[arg(long)]
        model_path: Option<PathBuf>,

        /// Custom Hugging Face download URL for a GGUF model
        #[arg(long)]
        model_url: Option<String>,

        /// Configure and download the fine-tuned tsugi model preset instead of stock Qwen2.5-Coder
        #[arg(long)]
        finetuned: bool,

        /// Force the stock Qwen2.5-Coder-1.5B-Instruct model preset instead of fine-tuned default
        #[arg(long)]
        stock: bool,

        /// Skip downloading the Qwen3-0.6B low-memory fallback model
        #[arg(long)]
        skip_fallback: bool,
    },

    /// View or configure hybrid model escalation and verification settings
    Config {
        #[command(subcommand)]
        action: ConfigActions,
    },

    /// Manage the local idle-timeout llama-server inference daemon
    Daemon {
        #[command(subcommand)]
        action: DaemonActions,
    },

    /// Internal idle watchdog process for auto-managed llama-server
    #[command(hide = true, name = "daemon-watchdog")]
    DaemonWatchdog {
        #[arg(long)]
        pid: u32,
        #[arg(long)]
        idle_secs: u64,
    },

    /// Git Guard safety net: automatic pre-operation snapshots
    Guard {
        #[command(subcommand)]
        action: GuardActions,
    },

    /// Silent fast checkpoint command invoked by Git guard hooks
    #[command(hide = true)]
    Checkpoint {
        #[arg(long)]
        quiet: bool,
    },

    /// Output shell integration script to hint tsugi on failed git commands
    Init {
        /// Shell type: powershell, bash, zsh, fish
        shell: String,
    },

    /// Clean up old snapshot refs (default: older than 30 days)
    Cleanup {
        /// Maximum age in days for snapshot retention
        #[arg(short, long, default_value = "30")]
        days: u32,
    },

    /// Split uncommitted working tree changes into atomic, logical commits
    Split {
        /// Preview proposed commits without executing them
        #[arg(long)]
        dry_run: bool,
    },

    /// Start interactive conversational Git co-pilot session
    Chat,

    /// Explain a Git command or strategy in plain English
    Explain {
        /// Git command to explain (e.g. "rebase --onto", "merge --ff-only")
        #[arg(trailing_var_arg = true)]
        cmd: Vec<String>,
    },

    /// Audit active branch for PR readiness (conventional commits, linear history, secret scan)
    #[command(name = "pr-ready")]
    PrReady {
        /// Target base branch to compare against (defaults to main/master)
        #[arg(short, long)]
        base: Option<String>,
    },

    /// Search for lost, deleted, or dangling commits using reflog and fsck
    Recover {
        /// Maximum number of recovered commits to display
        #[arg(short, long, default_value = "10")]
        limit: usize,
    },

    /// View and analyze commit history with Conventional Commits metrics
    Log {
        /// Maximum number of commits to inspect
        #[arg(short, long, default_value = "30")]
        limit: usize,

        /// Run commit graph intelligence analysis
        #[arg(long)]
        analyze: bool,
    },
}

#[derive(Subcommand)]
enum ConfigActions {
    /// Print active escalation and verification config (secrets redacted)
    Show,
    /// Configure dedicated escalation endpoint for semantic conflicts & repair
    SetEscalation(Box<EscalationCliOptions>),
    /// Clear merge escalation settings (returns to offline local 1.5B mode)
    ClearEscalation,
    /// Test connectivity and authentication for the configured escalation endpoint
    Test,
}

#[derive(Subcommand)]
enum DaemonActions {
    /// Inspect local llama-server daemon health, PID, and endpoint
    Status,
    /// Stop the running auto-managed llama-server daemon
    Stop,
}

#[derive(Subcommand)]
enum GuardActions {
    /// Install guard hooks into .git/hooks/
    Install {
        /// Install hooks globally via git core.hooksPath
        #[arg(long)]
        global: bool,
    },
    /// Uninstall guard hooks
    Uninstall {
        /// Uninstall global guard hooks
        #[arg(long)]
        global: bool,
    },
    /// Check guard hook installation status
    Status,
}

pub fn run() {
    let cli = Cli::parse();

    // Initialize tracing
    let filter = if cli.verbose {
        EnvFilter::new("debug")
    } else {
        EnvFilter::new("warn")
    };

    fmt::Subscriber::builder()
        .with_env_filter(filter)
        .with_target(false)
        .compact()
        .init();

    // Determine repository path
    let repo_path = cli
        .repo
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    // Execute the command (defaults to Fix with auto-diagnosis if invoked as bare `tsugi` or `git tsugi`)
    let result = match cli.command {
        Some(Commands::Fix { intent }) => {
            cmd_fix(
                &repo_path,
                &intent.join(" "),
                cli.yes,
                cli.force_dangerous,
                cli.json,
                cli.allow_edit,
            )
        }
        Some(Commands::Diagnose) => cmd_diagnose(&repo_path, cli.json),
        Some(Commands::Undo) => cmd_undo(&repo_path),
        Some(Commands::History { limit }) => cmd_history(&repo_path, limit),
        Some(Commands::Status) => cmd_status(),
        Some(Commands::Setup {
            skip_download,
            model_path,
            model_url,
            finetuned,
            stock,
            skip_fallback,
        }) => setup::run_setup(setup::SetupOptions {
            skip_download,
            model_path,
            model_url,
            use_finetuned: finetuned,
            use_stock: stock,
            skip_fallback,
        }),
        Some(Commands::Config { action }) => match action {
            ConfigActions::Show => cmd_config_show(cli.json),
            ConfigActions::SetEscalation(opts) => cmd_config_set_escalation(*opts),
            ConfigActions::ClearEscalation => cmd_config_clear_escalation(),
            ConfigActions::Test => cmd_config_test(cli.json),
        },
        Some(Commands::Daemon { action }) => match action {
            DaemonActions::Status => cmd_daemon_status(),
            DaemonActions::Stop => cmd_daemon_stop(),
        },
        Some(Commands::DaemonWatchdog { pid, idle_secs }) => {
            tsugi_core::daemon::run_idle_watchdog(pid, idle_secs);
            Ok(())
        }
        Some(Commands::Guard { action }) => match action {
            GuardActions::Install { global } => guard::install_hooks(&repo_path, global),
            GuardActions::Uninstall { global } => guard::uninstall_hooks(&repo_path, global),
            GuardActions::Status => guard::guard_status(&repo_path),
        },
        Some(Commands::Checkpoint { quiet }) => guard::cmd_checkpoint(&repo_path, quiet),
        Some(Commands::Init { shell }) => shell::print_shell_init(&shell),
        Some(Commands::Cleanup { days }) => cmd_cleanup(&repo_path, days),
        Some(Commands::Split { dry_run }) => cmd_split(&repo_path, dry_run, cli.yes, cli.json),
        Some(Commands::Chat) => cmd_chat(&repo_path, cli.allow_edit),
        Some(Commands::Explain { cmd }) => cmd_explain(&repo_path, &cmd.join(" ")),
        Some(Commands::PrReady { base }) => cmd_pr_ready(&repo_path, base.as_deref()),
        Some(Commands::Recover { limit }) => cmd_recover(&repo_path, limit),
        Some(Commands::Log { limit, analyze }) => cmd_log(&repo_path, limit, analyze),
        None => {
            if cli.json {
                cmd_fix(
                    &repo_path,
                    "",
                    cli.yes,
                    cli.force_dangerous,
                    cli.json,
                    cli.allow_edit,
                )
            } else {
                cmd_chat(&repo_path, cli.allow_edit)
            }
        }
    };

    if let Err(e) = result {
        eprintln!("\n  {} {}", "Error:".red().bold(), e);
        process::exit(1);
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Command Implementations
// ─────────────────────────────────────────────────────────────────────────────

/// Validate whether `--yes` is permitted to auto-confirm a plan without interactive review.
pub fn validate_auto_confirm_policy(
    risk_tier: RiskTier,
    requires_plan_confirm: bool,
    auto_confirm: bool,
    force_dangerous: bool,
) -> Result<()> {
    if auto_confirm && requires_plan_confirm && !force_dangerous {
        anyhow::bail!(
            "Refusing to auto-confirm a {} plan with `--yes` alone. Re-run interactively or pass `--yes --force-dangerous`.",
            risk_tier
        );
    }
    Ok(())
}

fn cmd_fix(
    repo_path: &Path,
    user_intent: &str,
    auto_confirm: bool,
    force_dangerous: bool,
    json_output: bool,
    allow_edit: bool,
) -> Result<()> {
    if !json_output {
        formatter::print_banner();
    }

    let config = load_config().context("Failed to load configuration")?;
    let engine = TsugiEngine::new(config)?;
    let mut adapter = workflow::TerminalAdapter::new(!json_output);

    match workflow::run_fix_turn(
        &engine,
        repo_path,
        user_intent,
        &[],
        workflow::FixTurnOptions {
            auto_confirm,
            force_dangerous,
            json_output,
            offer_conflict_menu: true,
            offer_lazy_setup: true,
            allow_explain_choice: false,
            is_repl: false,
            allow_file_edits: allow_edit,
        },
        &mut adapter,
    )? {
        workflow::TurnOutcome::Failed {
            failed_cmd: Some(cmd),
            error,
            ..
        } => {
            anyhow::bail!("Step `{cmd}` failed: {error} (run `tsugi undo` to restore pre-fix state)");
        }
        workflow::TurnOutcome::Failed { error, .. } => {
            anyhow::bail!("{error}");
        }
        _ => Ok(()),
    }
}

fn cmd_diagnose(repo_path: &Path, json_output: bool) -> Result<()> {
    let config = load_config().unwrap_or_default();
    let (state, tier0_plan) = tsugi_core::coordinator::diagnose_readonly(repo_path, &config)
        .context("Failed to probe repository state")?;

    if json_output {
        println!("{}", serde_json::to_string_pretty(&state)?);
    } else {
        formatter::print_banner();
        formatter::print_diagnosis(&state);

        // Guardrail-verified Tier-0 detection
        if let Some(plan) = tier0_plan {
            println!(
                "\n  💡 {}",
                "Tier-0 auto-detected a known issue:".cyan().bold()
            );
            formatter::print_plan(&plan);
            println!(
                "\n  Run {} to execute this fix.",
                "tsugi fix".white().bold()
            );
        } else if state.ongoing_operation.is_some() || !state.conflicts.is_empty() {
            println!(
                "\n  💡 {}",
                "Issue detected but requires AI analysis. Run:".cyan()
            );
            println!(
                "    {} \"describe your issue\"",
                "tsugi fix".white().bold()
            );
        } else {
            println!(
                "\n  {} {}",
                "✔".green().bold(),
                "Repository looks healthy!".green()
            );
        }
    }

    Ok(())
}

fn cmd_undo(repo_path: &Path) -> Result<()> {
    formatter::print_banner();

    let config = load_config().unwrap_or_default();
    let engine = TsugiEngine::new(config)?;
    let mut adapter = workflow::TerminalAdapter::new(false);
    workflow::run_undo_flow(&engine, repo_path, false, &mut adapter)?;
    Ok(())
}

fn cmd_history(repo_path: &Path, limit: usize) -> Result<()> {
    formatter::print_banner();

    let config = load_config().unwrap_or_default();
    let engine = TsugiEngine::new(config)?;

    let operations = engine
        .history(Some(&repo_path.to_string_lossy()), limit)
        .context("Failed to query operation history")?;

    formatter::print_history(&operations);

    Ok(())
}

/// Format hybrid escalation and verification configuration status without ever exposing raw secrets.
pub fn format_hybrid_escalation_status(cfg: &TsugiConfig) -> String {
    let summary = tsugi_core::inference_router::describe_escalation_status(cfg);
    let mut lines = Vec::new();

    if summary.configured {
        let base = summary.base_url.as_deref().unwrap_or_default();
        let protocol = summary.protocol.unwrap_or(BackendProtocol::OpenAiCompatible);
        let proto_source = if summary.protocol_inferred {
            "inferred"
        } else {
            "configured"
        };
        let model = summary
            .model
            .as_deref()
            .unwrap_or_else(|| tsugi_core::inference_router::default_model_for_protocol(protocol));

        lines.push(format!("merge_api_base: {base}"));
        lines.push(format!("merge_model: {model}"));
        lines.push(format!("merge_protocol: {:?} ({proto_source})", protocol));
    } else {
        lines.push("merge_api_base: not configured (local 1.5B offline mode)".to_string());
        let model_display = summary.model.as_deref().unwrap_or("not set");
        lines.push(format!("merge_model: {model_display}"));
        let proto_display = summary
            .protocol
            .map(|p| format!("{p:?} (configured)"))
            .unwrap_or_else(|| "auto (inferred from URL)".to_string());
        lines.push(format!("merge_protocol: {proto_display}"));
    }

    let key_status = if summary.api_key_set {
        "[set]"
    } else {
        "not set"
    };
    let key_env_note = summary
        .api_key_env
        .as_deref()
        .map(|env_name| format!(" (env var: {env_name})"))
        .unwrap_or_default();
    lines.push(format!("merge_api_key: {key_status}{key_env_note}"));

    lines.push(format!(
        "max_repair_iterations: {} (effective: {})",
        cfg.max_repair_iterations,
        cfg.effective_repair_iterations()
    ));

    let verify_override = cfg
        .conflict_verify_cmd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|c| format!(" | explicit conflict_verify_cmd: {c}"))
        .unwrap_or_default();
    lines.push(format!(
        "auto_detect_verify_cmd: {}{}",
        cfg.auto_detect_verify_cmd, verify_override
    ));
    lines.push(format!(
        "escalation_triggers: semantic_conflicts={}, multi_file_merges={}, failed_repairs={}, fallback_to_local={}",
        cfg.escalate_semantic_conflicts,
        cfg.escalate_multi_file_merges,
        cfg.escalate_failed_repairs,
        cfg.escalation_fallback_to_local
    ));

    lines.join("\n")
}

#[derive(clap::Args, Debug, Default)]
struct EscalationCliOptions {
    /// Preset defaults: ollama, openai, anthropic, gemini
    #[arg(long)]
    preset: Option<String>,
    /// Escalated endpoint base URL
    #[arg(long)]
    base_url: Option<String>,
    /// Model ID for the escalated endpoint
    #[arg(long)]
    model: Option<String>,
    /// Explicit protocol override: openai_compatible, anthropic, gemini
    #[arg(long)]
    protocol: Option<String>,
    /// Environment variable name holding the API key (never pass raw keys on CLI)
    #[arg(long)]
    api_key_env: Option<String>,
    /// Context window budget for escalated backends
    #[arg(long)]
    context_tokens: Option<usize>,
    /// Max output tokens for escalated backends
    #[arg(long)]
    generation_tokens: Option<usize>,
    /// Max agent loop iterations for escalated backends
    #[arg(long)]
    max_agent_steps: Option<usize>,
    /// Bounded compile/test repair iterations (clamped to 2..=4 at runtime)
    #[arg(long)]
    max_repair_iterations: Option<usize>,
    /// Explicit post-merge verification command override
    #[arg(long)]
    verify_cmd: Option<String>,
    /// Enable or disable repo-wide verification command auto-detection
    #[arg(long)]
    auto_detect_verify: Option<bool>,
    /// Fall back to local 1.5B model if escalation fails on non-repair tasks
    #[arg(long)]
    fallback_to_local: Option<bool>,
    /// Remove any legacy inline `merge_api_key` stored in config.json
    #[arg(long)]
    clear_inline_key: bool,
}

fn parse_backend_protocol(raw: &str) -> Result<BackendProtocol> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "openai_compatible" | "openai" | "openai-compatible" | "ollama" => {
            Ok(BackendProtocol::OpenAiCompatible)
        }
        "anthropic" | "claude" => Ok(BackendProtocol::Anthropic),
        "gemini" | "google" => Ok(BackendProtocol::Gemini),
        other => anyhow::bail!(
            "Unsupported protocol '{other}'. Expected one of: openai_compatible, anthropic, gemini"
        ),
    }
}

fn apply_escalation_options(cfg: &mut TsugiConfig, opts: EscalationCliOptions) -> Result<Vec<String>> {
    let mut warnings = Vec::new();

    if let Some(ref preset) = opts.preset {
        match preset.trim().to_ascii_lowercase().as_str() {
            "ollama" => {
                cfg.merge_api_base = Some("http://127.0.0.1:11434/v1".to_string());
                cfg.merge_protocol = Some(BackendProtocol::OpenAiCompatible);
                cfg.merge_model = Some("qwen2.5-coder:14b".to_string());
                cfg.merge_api_key_env = None;
            }
            "openai" => {
                cfg.merge_api_base = Some("https://api.openai.com/v1".to_string());
                cfg.merge_protocol = Some(BackendProtocol::OpenAiCompatible);
                cfg.merge_model = Some("gpt-4o".to_string());
                cfg.merge_api_key_env =
                    Some(tsugi_core::config::default_api_key_env(BackendProtocol::OpenAiCompatible).to_string());
            }
            "anthropic" => {
                cfg.merge_api_base = Some("https://api.anthropic.com".to_string());
                cfg.merge_protocol = Some(BackendProtocol::Anthropic);
                cfg.merge_model = Some("claude-sonnet-4-20250514".to_string());
                cfg.merge_api_key_env =
                    Some(tsugi_core::config::default_api_key_env(BackendProtocol::Anthropic).to_string());
            }
            "gemini" => {
                cfg.merge_api_base = Some("https://generativelanguage.googleapis.com".to_string());
                cfg.merge_protocol = Some(BackendProtocol::Gemini);
                cfg.merge_model = Some("gemini-2.5-pro".to_string());
                cfg.merge_api_key_env =
                    Some(tsugi_core::config::default_api_key_env(BackendProtocol::Gemini).to_string());
            }
            other => anyhow::bail!(
                "Unknown preset '{other}'. Expected one of: ollama, openai, anthropic, gemini"
            ),
        }
    }

    if let Some(url) = opts.base_url {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            anyhow::bail!("--base-url cannot be empty");
        }
        cfg.merge_api_base = Some(trimmed.to_string());
        if opts.protocol.is_none() && opts.preset.is_none() {
            cfg.merge_protocol = None;
        }
    }
    if let Some(model) = opts.model {
        let trimmed = model.trim();
        if trimmed.is_empty() {
            anyhow::bail!("--model cannot be empty");
        }
        cfg.merge_model = Some(trimmed.to_string());
    }
    if let Some(proto_raw) = opts.protocol {
        cfg.merge_protocol = Some(parse_backend_protocol(&proto_raw)?);
    }
    if let Some(env_name) = opts.api_key_env {
        let trimmed = env_name.trim();
        if trimmed.is_empty() {
            cfg.merge_api_key_env = None;
        } else {
            cfg.merge_api_key_env = Some(trimmed.to_string());
        }
    }
    if let Some(ctx) = opts.context_tokens {
        cfg.escalated_context_tokens = ctx;
    }
    if let Some(gen_tok) = opts.generation_tokens {
        cfg.escalated_generation_tokens = gen_tok;
    }
    if let Some(steps) = opts.max_agent_steps {
        cfg.escalated_max_agent_steps = steps;
    }
    if let Some(iters) = opts.max_repair_iterations {
        if !(2..=4).contains(&iters) {
            warnings.push(format!(
                "max_repair_iterations={iters} will be clamped to {} at runtime (supported range: 2..=4)",
                iters.clamp(2, 4)
            ));
        }
        cfg.max_repair_iterations = iters;
    }
    if let Some(cmd) = opts.verify_cmd {
        let trimmed = cmd.trim();
        cfg.conflict_verify_cmd = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
    }
    if let Some(auto_verify) = opts.auto_detect_verify {
        cfg.auto_detect_verify_cmd = auto_verify;
    }
    if let Some(fallback) = opts.fallback_to_local {
        cfg.escalation_fallback_to_local = fallback;
    }
    if opts.clear_inline_key {
        cfg.merge_api_key = None;
    }

    if let Some(ref env_name) = cfg.merge_api_key_env
        && std::env::var(env_name)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .is_none()
    {
        warnings.push(format!(
            "Environment variable '{env_name}' is not currently set in this shell"
        ));
    }
    if cfg
        .merge_api_key
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
    {
        warnings.push(
            "Inline `merge_api_key` is still set in config.json; prefer `--api-key-env` and `--clear-inline-key`"
                .to_string(),
        );
    }

    Ok(warnings)
}

fn cmd_config_show(json_out: bool) -> Result<()> {
    let cfg = load_config().unwrap_or_default();
    if json_out {
        let protocol = cfg
            .merge_api_base
            .as_deref()
            .map(|b| infer_protocol(b, cfg.merge_protocol));
        let payload = serde_json::json!({
            "merge_api_base": cfg.merge_api_base,
            "merge_model": cfg.merge_model,
            "merge_protocol": protocol,
            "merge_api_key_set": cfg.merge_api_key.as_deref().is_some_and(|s| !s.trim().is_empty()),
            "merge_api_key_env": cfg.merge_api_key_env,
            "escalated_context_tokens": cfg.escalated_context_tokens,
            "escalated_generation_tokens": cfg.escalated_generation_tokens,
            "escalated_max_agent_steps": cfg.escalated_max_agent_steps,
            "max_repair_iterations": cfg.max_repair_iterations,
            "effective_repair_iterations": cfg.effective_repair_iterations(),
            "auto_detect_verify_cmd": cfg.auto_detect_verify_cmd,
            "conflict_verify_cmd": cfg.conflict_verify_cmd,
            "escalate_semantic_conflicts": cfg.escalate_semantic_conflicts,
            "escalate_multi_file_merges": cfg.escalate_multi_file_merges,
            "escalate_failed_repairs": cfg.escalate_failed_repairs,
            "escalation_fallback_to_local": cfg.escalation_fallback_to_local,
            "allow_escalated_file_edits": cfg.allow_escalated_file_edits,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }
    formatter::print_banner();
    print_hybrid_escalation_status(&cfg);
    Ok(())
}

fn cmd_config_set_escalation(opts: EscalationCliOptions) -> Result<()> {
    let mut cfg = load_config().unwrap_or_default();
    let warnings = apply_escalation_options(&mut cfg, opts)?;
    save_config(&cfg)?;
    println!("\n  {} Saved escalation configuration.", "✔".green().bold());
    print_hybrid_escalation_status(&cfg);
    for w in warnings {
        println!("  {} {}", "⚠".yellow(), w.yellow());
    }
    println!(
        "\n  Run {} to verify connectivity and authentication.",
        "tsugi config test".white().bold()
    );
    Ok(())
}

fn cmd_config_clear_escalation() -> Result<()> {
    let mut cfg = load_config().unwrap_or_default();
    cfg.merge_api_base = None;
    cfg.merge_model = None;
    cfg.merge_protocol = None;
    cfg.merge_api_key = None;
    cfg.merge_api_key_env = None;
    save_config(&cfg)?;
    println!(
        "\n  {} Cleared escalation endpoint settings (offline local 1.5B mode active).",
        "✔".green().bold()
    );
    Ok(())
}

fn cmd_config_test(json_out: bool) -> Result<()> {
    let cfg = load_config().unwrap_or_default();
    let res = probe_escalated_endpoint(&cfg)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&res)?);
    } else {
        formatter::print_banner();
        println!(
            "\n  {} Escalation Endpoint Probe",
            if res.reachable { "✔".green().bold() } else { "✖".red().bold() }
        );
        println!("  · Endpoint:  {} ({:?})", res.base_url.cyan(), res.protocol);
        println!("  · Probe URL: {}", res.probe_url.dimmed());
        println!("  · Model:     {}", res.model.white().bold());
        println!("  · Auth:      {}", if res.auth_configured { "configured" } else { "not set" });
        println!("  · Latency:   {} ms", res.latency_ms);
        println!("  · Detail:    {}", res.detail);
    }
    if !res.reachable {
        anyhow::bail!("Escalation endpoint probe failed: {}", res.detail);
    }
    Ok(())
}

fn print_hybrid_escalation_status(cfg: &TsugiConfig) {
    println!("\n  {}", "Hybrid Escalation & Verification".white().bold());
    println!("  {}", "────────────────────────────────".dimmed());
    for line in format_hybrid_escalation_status(cfg).lines() {
        println!("  {} {}", "·".dimmed(), line);
    }
}

fn cmd_status() -> Result<()> {
    formatter::print_banner();
    let cfg = load_config().unwrap_or_default();

    match check_setup() {
        SetupStatus::Ready {
            primary_model,
            fallback_model,
            has_llama_cli,
            has_llama_server,
            server_endpoint,
        } => {
            println!("\n  {} tsugi is fully configured!", "✔".green().bold());
            if let Some(endpoint) = server_endpoint {
                println!("  {} Active inference endpoint: {}", "·".dimmed(), endpoint.cyan());
            }
            if let Some(ref base) = cfg.openai_api_base
                && !base.trim().is_empty()
            {
                println!(
                    "  {} OpenAI-compatible backend: {} (model: {})",
                    "·".dimmed(),
                    base.cyan(),
                    cfg.openai_model.as_deref().unwrap_or("default")
                );
            }
            if let Some(path) = primary_model {
                println!("  {} Primary model: {}", "·".dimmed(), path.display());
            }
            if let Some(path) = fallback_model {
                println!("  {} Fallback model: {}", "·".dimmed(), path.display());
            }
            println!(
                "  {} llama-server / llama-cli: {} / {}",
                "·".dimmed(),
                if has_llama_server {
                    "found".green().to_string()
                } else {
                    "not found".yellow().to_string()
                },
                if has_llama_cli {
                    "found".green().to_string()
                } else {
                    "not found".yellow().to_string()
                }
            );
            println!(
                "  {} CPU threads: {} (agentic_step_mode={}, kv_quant={})",
                "·".dimmed(),
                cfg.n_threads,
                cfg.agentic_step_mode,
                cfg.enable_kv_cache_quant
            );
        }
        SetupStatus::NoConfig => {
            formatter::print_setup_needed();
        }
        SetupStatus::MissingModel => {
            println!(
                "\n  {} Model files not found. Run {} to download.",
                "⚠".yellow(),
                "tsugi setup".white().bold()
            );
        }
        SetupStatus::MissingLlamaCli => {
            println!(
                "\n  {} llama-server/llama-cli not found. Run {} to install.",
                "⚠".yellow(),
                "tsugi setup".white().bold()
            );
        }
    }

    print_hybrid_escalation_status(&cfg);

    Ok(())
}

fn cmd_daemon_status() -> Result<()> {
    formatter::print_banner();
    let cfg = load_config().unwrap_or_default();
    let report = tsugi_core::daemon::daemon_status(&cfg);

    println!("\n  {}", "Inference Daemon Status".white().bold());
    println!("  {}", "───────────────────────".dimmed());
    if report.running {
        println!(
            "  {} Status:   {}",
            "✔".green().bold(),
            if report.healthy { "healthy & warm".green() } else { "starting".yellow() }
        );
        if let Some(ep) = report.endpoint {
            println!("  {} Endpoint: {}", "·".dimmed(), ep.cyan());
        }
        if let Some(state) = report.state {
            println!("  {} PID:      {}", "·".dimmed(), state.pid);
            println!("  {} Tier:     {:?}", "·".dimmed(), state.tier);
            println!("  {} Model:    {}", "·".dimmed(), state.model_path.display());
        }
    } else {
        println!("  {} Daemon is currently stopped (0 MB idle RAM).", "ℹ".cyan());
        println!("    It auto-starts on your next AI-assisted command and exits after {}s idle.", cfg.daemon_idle_timeout_secs);
    }
    Ok(())
}

fn cmd_daemon_stop() -> Result<()> {
    formatter::print_banner();
    if tsugi_core::daemon::stop_daemon()? {
        println!("\n  {} Stopped local llama-server daemon.", "✔".green().bold());
    } else {
        println!("\n  {} No managed llama-server daemon is running.", "ℹ".cyan());
    }
    Ok(())
}


fn cmd_cleanup(repo_path: &Path, days: u32) -> Result<()> {
    formatter::print_banner();

    let config = load_config().unwrap_or_default();
    let engine = TsugiEngine::new(config)?;

    let cleaned = engine.cleanup(repo_path, days)
        .context("Cleanup failed")?;

    println!(
        "\n  🧹 Cleaned up {} old snapshot(s) (older than {} days)",
        cleaned,
        days
    );

    Ok(())
}

fn cmd_split(repo_path: &Path, dry_run: bool, auto_confirm: bool, json_output: bool) -> Result<()> {
    if !json_output {
        formatter::print_banner();
    }

    let config = load_config().context("Failed to load configuration")?;
    let engine = TsugiEngine::new(config)?;
    split_ui::run_split_workflow(&engine, repo_path, dry_run, auto_confirm, json_output)?;
    Ok(())
}

fn cmd_chat(repo_path: &Path, allow_edit: bool) -> Result<()> {
    formatter::print_banner();
    let config = load_config().context("Failed to load configuration")?;
    let engine = TsugiEngine::new(config)?;
    let mut session = repl::ReplSession::new(repo_path.to_path_buf(), engine, allow_edit);
    session.start()
}

fn cmd_explain(repo_path: &Path, cmd_str: &str) -> Result<()> {
    use std::io::Write;

    formatter::print_banner();
    let config = load_config().unwrap_or_default();
    let engine = TsugiEngine::new(config)?;
    let state = engine.probe(repo_path).ok();

    println!("\n  {} Command Explanation:\n", "💡".cyan().bold());
    print!("  ");
    let _ = std::io::stdout().flush();

    let mut on_delta = |chunk: &str| {
        print!("{chunk}");
        let _ = std::io::stdout().flush();
    };
    let res = engine.explain_command_streaming(cmd_str, state.as_ref(), &mut on_delta);
    println!("\n");
    res?;
    Ok(())
}

fn cmd_pr_ready(repo_path: &Path, base: Option<&str>) -> Result<()> {
    formatter::print_banner();
    let report = pr_check::run_pr_check(repo_path, base)?;
    report.print_summary();
    Ok(())
}

fn cmd_recover(repo_path: &Path, limit: usize) -> Result<()> {
    formatter::print_banner();
    let commits = recover::find_lost_commits(repo_path, limit)?;
    recover::print_recovery_list(&commits);
    Ok(())
}

fn cmd_log(repo_path: &Path, limit: usize, analyze: bool) -> Result<()> {
    formatter::print_banner();
    let config = load_config().unwrap_or_default();
    let engine = TsugiEngine::new(config)?;
    let state = engine.probe(repo_path)?;
    println!("\n  {} Recent Commits (last {}):", "📜".cyan().bold(), state.recent_commits.len().min(limit));
    for c in state.recent_commits.iter().take(limit) {
        println!("    {} {} - {}", c.sha_short.yellow().bold(), c.message_oneline.white(), c.author.dimmed());
    }

    if analyze {
        let report = tsugi_core::log_analysis::analyze_commits(&state.recent_commits);
        println!("\n  {} Commit Graph Intelligence Analysis:", "📊".cyan().bold());
        println!("    • Conventional Commits Compliance: {:.1}%", report.conventional_compliance_pct);
        println!("    • WIP / Fixup Commits Detected: {}", report.wip_commits_count);
        println!("    • Merge Commits in History: {}", report.merge_commits_count);
        if !report.recommendations.is_empty() {
            println!("\n  {} Recommendations:", "💡".cyan().bold());
            for rec in &report.recommendations {
                println!("    • {}", rec.yellow());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_yes_cannot_auto_confirm_dangerous_without_force_dangerous() {
        assert!(validate_auto_confirm_policy(RiskTier::ReadOnly, false, true, false).is_ok());
        assert!(validate_auto_confirm_policy(RiskTier::MutatingSafe, false, true, false).is_ok());
        assert!(validate_auto_confirm_policy(RiskTier::MutatingDangerous, true, true, false).is_err());
        assert!(validate_auto_confirm_policy(RiskTier::HistoryRewrite, true, true, false).is_err());
        assert!(validate_auto_confirm_policy(RiskTier::MutatingDangerous, true, true, true).is_ok());
        assert!(validate_auto_confirm_policy(RiskTier::HistoryRewrite, true, true, true).is_ok());
    }

    #[test]
    fn test_status_redacts_merge_api_key_and_shows_escalation_fields() {
        let cfg = TsugiConfig {
            merge_api_base: Some("https://api.anthropic.com".to_string()),
            merge_model: Some("claude-sonnet-4-20250514".to_string()),
            merge_api_key: Some("sk-ant-super-secret-token-998877".to_string()),
            merge_api_key_env: Some("CUSTOM_MERGE_KEY_ENV".to_string()),
            max_repair_iterations: 4,
            auto_detect_verify_cmd: true,
            conflict_verify_cmd: Some("cargo test --workspace".to_string()),
            ..Default::default()
        };

        let formatted = format_hybrid_escalation_status(&cfg);

        // Secret key MUST NEVER appear in status output
        assert!(
            !formatted.contains("sk-ant-super-secret-token-998877"),
            "Raw merge_api_key leaked into status output:\n{formatted}"
        );
        assert!(formatted.contains("merge_api_key: [set] (env var: CUSTOM_MERGE_KEY_ENV)"));
        assert!(formatted.contains("merge_api_base: https://api.anthropic.com"));
        assert!(formatted.contains("merge_model: claude-sonnet-4-20250514"));
        assert!(formatted.contains("merge_protocol: Anthropic (inferred)"));
        assert!(formatted.contains("max_repair_iterations: 4 (effective: 4)"));
        assert!(formatted.contains("auto_detect_verify_cmd: true"));
        assert!(formatted.contains("explicit conflict_verify_cmd: cargo test --workspace"));
    }

    #[test]
    fn test_status_shows_unconfigured_escalation_and_unset_key() {
        let cfg = TsugiConfig {
            merge_api_base: None,
            merge_api_key: Some("   ".to_string()),
            max_repair_iterations: 1, // clamped to 2 effective
            ..Default::default()
        };

        let formatted = format_hybrid_escalation_status(&cfg);
        assert!(formatted.contains("merge_api_base: not configured"));
        assert!(formatted.contains("merge_api_key: not set"));
        assert!(formatted.contains("max_repair_iterations: 1 (effective: 2)"));
    }

    #[test]
    fn test_apply_escalation_options_presets_and_inline_cleanup() {
        let mut cfg = TsugiConfig {
            merge_api_key: Some("legacy-inline".to_string()),
            ..Default::default()
        };
        let warnings = apply_escalation_options(
            &mut cfg,
            EscalationCliOptions {
                preset: Some("anthropic".to_string()),
                max_repair_iterations: Some(9),
                clear_inline_key: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(cfg.merge_api_base.as_deref(), Some("https://api.anthropic.com"));
        assert_eq!(cfg.merge_protocol, Some(BackendProtocol::Anthropic));
        assert_eq!(cfg.merge_api_key_env.as_deref(), Some("ANTHROPIC_API_KEY"));
        assert!(cfg.merge_api_key.is_none());
        assert!(warnings.iter().any(|w| w.contains("clamped to 4")));

        apply_escalation_options(
            &mut cfg,
            EscalationCliOptions {
                preset: Some("ollama".to_string()),
                model: Some("qwen2.5-coder:32b".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(cfg.merge_api_base.as_deref(), Some("http://127.0.0.1:11434/v1"));
        assert_eq!(cfg.merge_model.as_deref(), Some("qwen2.5-coder:32b"));
        assert!(cfg.merge_api_key_env.is_none());
    }

    #[test]
    fn test_apply_escalation_options_rejects_bad_preset_and_protocol() {
        let mut cfg = TsugiConfig::default();
        assert!(apply_escalation_options(
            &mut cfg,
            EscalationCliOptions {
                preset: Some("unknown".to_string()),
                ..Default::default()
            }
        )
        .is_err());
        assert!(parse_backend_protocol("grpc").is_err());
    }
}

