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

use std::path::PathBuf;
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
mod split_ui;

use tsugi_core::{
    config::{check_setup, load_config, SetupStatus},
    formatter,
    probe,
    tier0,
    types::RiskTier,
    AgentPlanOutcome, RecoveryExecutionOutcome, TerminalObserver, TsugiEngine,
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

    /// Skip all confirmation prompts (use with caution)
    #[arg(long, global = true)]
    yes: bool,

    /// Output in JSON format (for scripting/integration)
    #[arg(long, global = true)]
    json: bool,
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
        Some(Commands::Fix { intent }) => cmd_fix(&repo_path, &intent.join(" "), cli.yes, cli.json),
        Some(Commands::Diagnose) => cmd_diagnose(&repo_path, cli.json),
        Some(Commands::Undo) => cmd_undo(&repo_path),
        Some(Commands::History { limit }) => cmd_history(&repo_path, limit),
        Some(Commands::Status) => cmd_status(),
        Some(Commands::Setup { skip_download, model_path, model_url, finetuned }) => {
            setup::run_setup(setup::SetupOptions {
                skip_download,
                model_path,
                model_url,
                use_finetuned: finetuned,
            })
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
        Some(Commands::Chat) => cmd_chat(&repo_path),
        Some(Commands::Explain { cmd }) => cmd_explain(&repo_path, &cmd.join(" ")),
        Some(Commands::PrReady { base }) => cmd_pr_ready(&repo_path, base.as_deref()),
        Some(Commands::Recover { limit }) => cmd_recover(&repo_path, limit),
        Some(Commands::Log { limit, analyze }) => cmd_log(&repo_path, limit, analyze),
        None => {
            if cli.json {
                cmd_fix(&repo_path, "", cli.yes, cli.json)
            } else {
                cmd_chat(&repo_path)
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

fn cmd_fix(repo_path: &PathBuf, user_intent: &str, auto_confirm: bool, json_output: bool) -> Result<()> {
    if !json_output {
        formatter::print_banner();
    }

    let config = load_config().context("Failed to load configuration")?;
    let engine = TsugiEngine::new(config)?;

    // Layer 1: Probe repository state
    let mut state = engine.probe(repo_path)
        .context("Failed to probe repository state")?;

    if !json_output {
        formatter::print_diagnosis(&state);
    }

    // Interactive quick-choice conflict resolution menu
    let mut resolved_conflicts_first = false;
    if !auto_confirm && !json_output && !state.conflicts.is_empty() {
        if let Some(conflict) = state.conflicts.iter().find(|c| c.primary_hunk.is_some()) {
            match conflict_ui::prompt_conflict_resolution(conflict)? {
                conflict_ui::ConflictChoice::KeepOurs => {
                    conflict_ui::resolve_with_checkout(repo_path, &conflict.path, true)?;
                    println!("  {} Run 'tsugi' to verify remaining status or continue operation.", "💡".cyan());
                    return Ok(());
                }
                conflict_ui::ConflictChoice::KeepTheirs => {
                    conflict_ui::resolve_with_checkout(repo_path, &conflict.path, false)?;
                    println!("  {} Run 'tsugi' to verify remaining status or continue operation.", "💡".cyan());
                    return Ok(());
                }
                conflict_ui::ConflictChoice::LetAiResolve => {
                    let resolved = conflict_ui::resolve_all_conflicts_with_ai(
                        &engine,
                        repo_path,
                        &state,
                        None,
                        auto_confirm,
                    )?;
                    state = engine.probe(repo_path)?;
                    if !state.conflicts.is_empty() {
                        println!(
                            "  {} Resolved {} file(s); {} conflicted file(s) still remain.",
                            "ℹ".cyan(),
                            resolved,
                            state.conflicts.len()
                        );
                        return Ok(());
                    }
                    resolved_conflicts_first = resolved > 0;
                }
                conflict_ui::ConflictChoice::Cancel => {
                    println!("  {} Conflict resolution cancelled.", "✖".red());
                    return Ok(());
                }
            }
        }
    }

    let effective_intent = if resolved_conflicts_first && user_intent.trim().is_empty() {
        "All conflicts resolved and staged, continue operation"
    } else {
        user_intent
    };

    // Layer 2 & 3: Bounded agentic loop (Observe -> Inspect -> Plan)
    let plan = match engine.plan_agentic(repo_path, effective_intent, &[])? {
        AgentPlanOutcome::Ready { plan, observations } => {
            if !json_output && !observations.is_empty() {
                println!(
                    "  {} Agent gathered {} read-only inspection observation(s).",
                    "🔎".cyan(),
                    observations.len()
                );
            }
            plan
        }
        AgentPlanOutcome::ResolveConflicts { files, .. } => {
            if json_output {
                anyhow::bail!("Active conflicts require interactive or AI 3-way resolution in: {:?}", files);
            }
            let target_opt = if files.is_empty() { None } else { Some(files.as_slice()) };
            let resolved = conflict_ui::resolve_all_conflicts_with_ai(
                &engine,
                repo_path,
                &state,
                target_opt,
                auto_confirm,
            )?;
            println!(
                "  {} AI conflict synthesis resolved {} file(s). Run `tsugi fix` to continue ongoing operation.",
                "✔".green().bold(),
                resolved
            );
            return Ok(());
        }
        AgentPlanOutcome::ClarificationNeeded { question, .. } => {
            println!("\n  {} {}", "❓ Clarification needed:".yellow().bold(), question);
            if auto_confirm || json_output {
                return Ok(());
            }
            print!("  {} ", "Your answer:".cyan().bold());
            std::io::Write::flush(&mut std::io::stdout()).ok();
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer)?;
            let combined_intent = format!("{effective_intent} (User clarification: {})", answer.trim());
            match engine.plan_agentic(repo_path, &combined_intent, &[])? {
                AgentPlanOutcome::Ready { plan, .. } => plan,
                _ => {
                    println!("  {} Could not finalize plan after clarification.", "✖".red());
                    return Ok(());
                }
            }
        }
        AgentPlanOutcome::SetupNeeded => {
            if !json_output && setup::ensure_model_lazy()? {
                let reloaded_config = load_config().context("Failed to reload configuration")?;
                let reloaded_engine = TsugiEngine::new(reloaded_config)?;
                match reloaded_engine.plan_agentic(repo_path, effective_intent, &[])? {
                    AgentPlanOutcome::Ready { plan, .. } => plan,
                    _ => {
                        formatter::print_setup_needed();
                        return Ok(());
                    }
                }
            } else {
                if !json_output {
                    formatter::print_setup_needed();
                    println!(
                        "\n  {} {}",
                        "Hint:".cyan().bold(),
                        "Tier-0 fast-path couldn't match this issue. A local AI model is needed."
                    );
                    println!(
                        "  Run {} to set up the AI engine.",
                        "tsugi setup".white().bold()
                    );
                }
                return Ok(());
            }
        }
    };

    if json_output {
        println!("{}", serde_json::to_string_pretty(&plan)?);
        return Ok(());
    }

    // Print the plan
    formatter::print_plan(&plan);

    // For dangerous plans or plans containing dangerous steps, require explicit go-ahead
    let requires_plan_confirm = matches!(plan.risk_tier, RiskTier::MutatingDangerous | RiskTier::HistoryRewrite)
        || plan.execution_steps.iter().any(|s| s.requires_confirmation);
    if requires_plan_confirm && !auto_confirm {
        println!(
            "\n  {} {}",
            "⚠".yellow(),
            "This operation is classified as dangerous. Review the plan above carefully.".yellow()
        );
        print!(
            "  {} ",
            "Proceed with execution? [y/N]:".yellow().bold()
        );
        std::io::Write::flush(&mut std::io::stdout()).ok();

        let mut input = String::new();
        std::io::stdin().read_line(&mut input)?;
        if !matches!(input.trim().to_lowercase().as_str(), "y" | "yes") {
            println!("  {} Aborted", "✖".red().bold());
            return Ok(());
        }
    }

    // Execute the plan through the observer seam with automatic recovery support
    println!("\n{}", "─── Executing ─────────────────────────────".dimmed());

    let observer = TerminalObserver::new(auto_confirm);
    match engine.execute_with_recovery(repo_path, &plan, effective_intent, &observer)? {
        RecoveryExecutionOutcome::Completed { .. } => {
            println!("\n  {} {}", "✔".green().bold(), "Resolution complete!".green().bold());
        }
        RecoveryExecutionOutcome::Recovered { recovery_plan, .. } => {
            println!(
                "\n  {} Recovered from mid-plan error using: {}",
                "✔".green().bold(),
                recovery_plan.root_cause.cyan()
            );
        }
        RecoveryExecutionOutcome::FailedWithSnapshot { failed_cmd, error, .. } => {
            anyhow::bail!("Step `{failed_cmd}` failed: {error} (run `tsugi undo` to restore pre-fix state)");
        }
    }

    Ok(())
}

fn cmd_diagnose(repo_path: &PathBuf, json_output: bool) -> Result<()> {
    let state = probe::probe_repo_state(repo_path)
        .context("Failed to probe repository state")?;

    if json_output {
        println!("{}", serde_json::to_string_pretty(&state)?);
    } else {
        formatter::print_banner();
        formatter::print_diagnosis(&state);

        // Also show what Tier-0 would do (without user intent)
        if let Some(plan) = tier0::try_resolve(&state, "") {
            println!(
                "\n  {} {}",
                "💡".to_string(),
                "Tier-0 auto-detected a known issue:".cyan().bold()
            );
            formatter::print_plan(&plan);
            println!(
                "\n  Run {} to execute this fix.",
                "tsugi fix".white().bold()
            );
        } else if state.ongoing_operation.is_some() || !state.conflicts.is_empty() {
            println!(
                "\n  {} {}",
                "💡".to_string(),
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

fn cmd_undo(repo_path: &PathBuf) -> Result<()> {
    formatter::print_banner();

    let config = load_config().unwrap_or_default();
    let engine = TsugiEngine::new(config)?;

    let snapshot = engine.vault().get_latest_snapshot_for_repo(repo_path)
        .context("Failed to query snapshots")?;

    match snapshot {
        Some(snap) => {
            println!(
                "\n  {} Restoring to: {} ({})",
                "↩".yellow(),
                snap.head_sha[..7.min(snap.head_sha.len())].white().bold(),
                snap.plan_summary.dimmed()
            );

            print!(
                "  {} ",
                "Confirm undo? [y/N]:".yellow().bold()
            );
            std::io::Write::flush(&mut std::io::stdout()).ok();

            let mut input = String::new();
            std::io::stdin().read_line(&mut input)?;
            if !matches!(input.trim().to_lowercase().as_str(), "y" | "yes") {
                println!("  {} Cancelled", "✖".red().bold());
                return Ok(());
            }

            engine.undo(repo_path)
                .context("Snapshot restore failed")?;

            formatter::print_undo_result(true, &snap.plan_summary);
        }
        None => {
            println!(
                "\n  {} No snapshots available for undo.",
                "ℹ".cyan()
            );
            println!("  tsugi only stores snapshots for mutating operations.");
        }
    }

    Ok(())
}

fn cmd_history(repo_path: &PathBuf, limit: usize) -> Result<()> {
    formatter::print_banner();

    let config = load_config().unwrap_or_default();
    let engine = TsugiEngine::new(config)?;

    let operations = engine
        .history(Some(&repo_path.to_string_lossy()), limit)
        .context("Failed to query operation history")?;

    formatter::print_history(&operations);

    Ok(())
}

fn cmd_status() -> Result<()> {
    formatter::print_banner();

    match check_setup() {
        SetupStatus::Ready {
            primary_model,
            fallback_model,
            has_llama_cli,
            server_endpoint,
        } => {
            println!("\n  {} tsugi is fully configured!", "✔".green().bold());
            if let Some(endpoint) = server_endpoint {
                println!("  {} Local llama-server: {}", "·".dimmed(), endpoint.cyan());
            }
            if let Some(path) = primary_model {
                println!("  {} Primary model: {}", "·".dimmed(), path.display());
            }
            if let Some(path) = fallback_model {
                println!("  {} Fallback model: {}", "·".dimmed(), path.display());
            }
            println!(
                "  {} llama-cli: {}",
                "·".dimmed(),
                if has_llama_cli {
                    "found".green().to_string()
                } else {
                    "not found (using llama-server or needs install)".yellow().to_string()
                }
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
                "\n  {} llama-cli not found. Install llama.cpp or add it to your PATH.",
                "⚠".yellow(),
            );
        }
    }

    Ok(())
}


fn cmd_cleanup(repo_path: &PathBuf, days: u32) -> Result<()> {
    formatter::print_banner();

    let config = load_config().unwrap_or_default();
    let engine = TsugiEngine::new(config)?;

    let cleaned = engine.cleanup(repo_path, days)
        .context("Cleanup failed")?;

    println!(
        "\n  {} Cleaned up {} old snapshot(s) (older than {} days)",
        "🧹".to_string(),
        cleaned,
        days
    );

    Ok(())
}

fn cmd_split(repo_path: &PathBuf, dry_run: bool, auto_confirm: bool, json_output: bool) -> Result<()> {
    if !json_output {
        formatter::print_banner();
    }

    let config = load_config().context("Failed to load configuration")?;
    let engine = TsugiEngine::new(config)?;

    let plan = engine.plan_split(repo_path)?;

    if json_output {
        println!("{}", serde_json::to_string_pretty(&plan)?);
        return Ok(());
    }

    split_ui::print_split_plan(&plan);

    if dry_run {
        println!("  {} Dry run mode enabled. No commits were created.", "ℹ".cyan());
        return Ok(());
    }

    if !auto_confirm {
        let confirmed = split_ui::prompt_split_confirmation()?;
        if !confirmed {
            println!("  {} Commit split cancelled. Working tree untouched.", "✖".red());
            return Ok(());
        }
    }

    println!("\n{}", "─── Executing Progressive Commits ─────────".dimmed());

    let observer = TerminalObserver::new(auto_confirm);
    let executed = engine.execute_split(repo_path, &plan, &observer)?;

    println!(
        "\n  {} Successfully created {} atomic commit(s)!",
        "✔".green().bold(),
        executed.len().to_string().cyan().bold()
    );
    for msg in &executed {
        println!("    · {}", msg.green());
    }
    println!("\n  {} Run 'tsugi undo' if you want to revert these commits.", "💡".cyan());

    Ok(())
}

fn cmd_chat(repo_path: &PathBuf) -> Result<()> {
    formatter::print_banner();
    let config = load_config().context("Failed to load configuration")?;
    let engine = TsugiEngine::new(config)?;
    let mut session = repl::ReplSession::new(repo_path.clone(), engine);
    session.start()
}

fn cmd_explain(repo_path: &PathBuf, cmd_str: &str) -> Result<()> {
    formatter::print_banner();
    let config = load_config().unwrap_or_default();
    let state = probe::probe_repo_state(repo_path).ok();
    let explanation = tsugi_core::explain::explain_command(cmd_str, state.as_ref(), &config)?;
    println!("\n  {} Command Explanation:\n", "💡".cyan().bold());
    println!("  {}\n", explanation.white());
    Ok(())
}

fn cmd_pr_ready(repo_path: &PathBuf, base: Option<&str>) -> Result<()> {
    formatter::print_banner();
    let report = pr_check::run_pr_check(repo_path, base)?;
    report.print_summary();
    Ok(())
}

fn cmd_recover(repo_path: &PathBuf, limit: usize) -> Result<()> {
    formatter::print_banner();
    let commits = recover::find_lost_commits(repo_path, limit)?;
    recover::print_recovery_list(&commits);
    Ok(())
}

fn cmd_log(repo_path: &PathBuf, limit: usize, analyze: bool) -> Result<()> {
    formatter::print_banner();
    let state = probe::probe_repo_state(repo_path)?;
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

