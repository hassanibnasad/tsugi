//! # Conversational REPL Git Co-Pilot Loop (`tsugi chat` / interactive mode)
//!
//! Provides an interactive terminal session where developers converse naturally
//! with tsugi. Maintains an in-memory rolling session context window (<2MB RAM)
//! so users can iterate on complex Git states conversationally.

use std::collections::VecDeque;
use std::io::{self, Write};
use std::path::PathBuf;

use anyhow::Result;
use colored::Colorize;
use tsugi_core::{
    formatter,
    types::{HeadState, SessionTurn},
    TsugiEngine,
};

use crate::workflow::{self, FixTurnOptions, TerminalAdapter, TurnOutcome};

const MAX_SESSION_TURNS: usize = 10;

pub struct ReplSession {
    repo_path: PathBuf,
    engine: TsugiEngine,
    turns: VecDeque<SessionTurn>,
    allow_edit: bool,
}

impl ReplSession {
    pub fn new(repo_path: PathBuf, engine: TsugiEngine, allow_edit: bool) -> Self {
        let esc = tsugi_core::inference_router::describe_escalation_status(engine.config());
        if esc.configured
            && let (Some(base), Some(proto)) = (esc.base_url, esc.protocol)
        {
            let model = esc.model.as_deref().unwrap_or("default");
            println!(
                "  {} Hybrid merge/repair escalation: {} ({:?}) at {}",
                "🔀".cyan(),
                model.cyan(),
                proto,
                base.dimmed()
            );
        }

        if tsugi_core::engine::should_prefer_openai_over_local_daemon(engine.config()) {
            if let Some(ref base) = engine.config().openai_api_base {
                let model = engine
                    .config()
                    .openai_model
                    .as_deref()
                    .unwrap_or("default");
                println!(
                    "  {} Using OpenAI-compatible endpoint {} ({})",
                    "⚡".cyan(),
                    base.dimmed(),
                    model.cyan()
                );
            }
        } else if let Ok(Some(endpoint)) = crate::spinner::with_spinner(
            true,
            "Warming local AI daemon...",
            || tsugi_core::daemon::ensure_daemon_ready(engine.config()),
        ) {
            println!("  {} Warm KV-cached daemon ready at {}", "⚡".cyan(), endpoint.dimmed());
        }
        let restored_turns = engine
            .recent_session_turns(&repo_path, MAX_SESSION_TURNS)
            .unwrap_or_default();
        if !restored_turns.is_empty() {
            println!(
                "  {} Resumed {} previous turn(s) for this repo (type 'clear' to reset).",
                "🕘".dimmed(),
                restored_turns.len()
            );
        }
        let mut turns = VecDeque::with_capacity(MAX_SESSION_TURNS);
        turns.extend(restored_turns);
        Self {
            repo_path,
            engine,
            turns,
            allow_edit,
        }
    }

    pub fn start(&mut self) -> Result<()> {
        println!("{}", "次 tsugi — Enterprise Git Co-Pilot (Interactive Session)".cyan().bold());
        println!("{}", "Type your request in plain English. Type 'help' for commands, 'exit' to quit.\n".dimmed());

        // Probe initial repository state and show quick summary
        if let Ok(state) = self.engine.probe(&self.repo_path) {
            let branch_name = match state.head {
                HeadState::Attached { ref branch, .. } => branch.cyan().bold(),
                HeadState::Detached { ref commit_sha } => format!("detached at {}", &commit_sha[..7.min(commit_sha.len())]).yellow().bold(),
                HeadState::Unborn { ref branch } => format!("unborn ({})", branch).dimmed(),
            };
            println!("  {} Repository: {} (Branch: {})", "📁".dimmed(), self.repo_path.display().to_string().bold(), branch_name);
            if state.working_tree.has_changes() {
                println!("  {} Working tree has uncommitted modifications", "⚠".yellow());
            } else {
                println!("  {} Working tree is clean", "✔".green());
            }
            if let Some(ref op) = state.ongoing_operation {
                println!("  {} In-progress operation: {}", "⚡".yellow().bold(), op.to_string().yellow().bold());
            }
            if !state.conflicts.is_empty() {
                println!("  {} Active merge/rebase conflicts in {} file(s)", "💥".red().bold(), state.conflicts.len());
            }
        }
        println!();

        loop {
            print!("{} ", "tsugi ›".cyan().bold());
            io::stdout().flush().ok();

            let mut input = String::new();
            match io::stdin().read_line(&mut input) {
                Ok(0) => {
                    println!("\n  {} Session ended.", "👋".dimmed());
                    break;
                }
                Err(_) => break,
                Ok(_) => {}
            }

            let query = input.trim();
            if query.is_empty() {
                continue;
            }

            match query.to_lowercase().as_str() {
                "exit" | "quit" | "q" => {
                    println!("  {} Session ended.", "👋".dimmed());
                    break;
                }
                "help" | "?" => {
                    self.print_help();
                    continue;
                }
                "clear" | "reset-chat" => {
                    self.turns.clear();
                    match self.engine.clear_session_turns(&self.repo_path) {
                        Ok(n) => println!(
                            "  {} Cleared {n} persisted chat turn(s) for this repo.",
                            "✔".green().bold()
                        ),
                        Err(e) => eprintln!("  {} Failed to clear chat history: {e}", "✖".red()),
                    }
                    continue;
                }
                "status" | "diagnose" => {
                    if let Ok(state) = self.engine.probe(&self.repo_path) {
                        formatter::print_diagnosis(&state);
                    }
                    continue;
                }
                "split" | "split --dry-run" => {
                    let dry_run = query.to_lowercase().contains("--dry-run");
                    match crate::split_ui::run_split_workflow(
                        &self.engine,
                        &self.repo_path,
                        dry_run,
                        false,
                        false,
                    ) {
                        Ok(Some(executed)) => {
                            self.record_turn(
                                query,
                                &format!("Split working tree into {} commit(s)", executed.len()),
                                true,
                                executed,
                                None,
                            );
                        }
                        Ok(None) => {}
                        Err(e) => eprintln!("\n  {} {}\n", "✖".red().bold(), e),
                    }
                    continue;
                }
                "undo" => {
                    let mut adapter = TerminalAdapter::new(false);
                    if let Err(e) =
                        workflow::run_undo_flow(&self.engine, &self.repo_path, false, &mut adapter)
                    {
                        eprintln!("  {} Undo failed: {}", "✖".red(), e);
                    }
                    continue;
                }
                "pr-ready" | "pr" => {
                    let _ = crate::pr_check::run_pr_check(&self.repo_path, None)
                        .map(|r| r.print_summary());
                    continue;
                }
                "recover" => {
                    if let Ok(lost) = crate::recover::find_lost_commits(&self.repo_path, 10) {
                        crate::recover::print_recovery_list(&lost);
                    }
                    continue;
                }
                _ => {}
            }

            // Handle explain prefix (probes RepoState consistently with `tsugi explain`)
            if query.starts_with("explain") {
                let target = query.trim_start_matches("explain").trim();
                let state = self.engine.probe(&self.repo_path).ok();
                println!("\n  {} Command Explanation:\n", "💡".cyan().bold());
                print!("  ");
                let _ = io::stdout().flush();
                let mut on_delta = |chunk: &str| {
                    print!("{chunk}");
                    let _ = io::stdout().flush();
                };
                match self
                    .engine
                    .explain_command_streaming(target, state.as_ref(), &mut on_delta)
                {
                    Ok(_) => println!("\n"),
                    Err(e) => eprintln!("\n  {} {}\n", "✖".red().bold(), e),
                }
                continue;
            }

            // Handle permissioned non-Git edit/test command (`edit <request>` or `/edit <request>`)
            let lower_query = query.to_ascii_lowercase();
            if lower_query == "edit" || lower_query == "/edit" {
                println!(
                    "  {} Usage: edit <request> (or /edit <request>)",
                    "ℹ".cyan()
                );
                continue;
            }
            if lower_query.starts_with("edit ") || lower_query.starts_with("/edit ") {
                let req = query
                    .split_once(' ')
                    .map(|(_, rest)| rest.trim())
                    .unwrap_or("");
                if req.is_empty() {
                    println!(
                        "  {} Usage: edit <request> (or /edit <request>)",
                        "ℹ".cyan()
                    );
                    continue;
                }
                if let Err(e) = self.handle_turn_with_edit(req, true) {
                    eprintln!("\n  {} {}\n", "✖".red().bold(), e);
                }
                continue;
            }

            // Regular conversational Git request
            if let Err(e) = self.handle_turn(query) {
                eprintln!("\n  {} {}\n", "✖".red().bold(), e);
            }
        }

        Ok(())
    }

    fn handle_turn(&mut self, query: &str) -> Result<()> {
        let allow_file_edits = self.allow_edit || self.engine.config().allow_escalated_file_edits;
        self.handle_turn_with_edit(query, allow_file_edits)
    }

    fn handle_turn_with_edit(&mut self, query: &str, allow_file_edits: bool) -> Result<()> {
        let history: Vec<SessionTurn> = self.turns.iter().cloned().collect();
        let mut adapter = TerminalAdapter::new(true);
        let outcome = workflow::run_fix_turn(
            &self.engine,
            &self.repo_path,
            query,
            &history,
            FixTurnOptions {
                auto_confirm: false,
                force_dangerous: false,
                json_output: false,
                offer_conflict_menu: true,
                offer_lazy_setup: true,
                allow_explain_choice: true,
                is_repl: true,
                allow_file_edits,
            },
            &mut adapter,
        )?;

        match outcome {
            TurnOutcome::Completed {
                root_cause,
                executed_commands,
                outcome_note,
            } => self.record_turn(query, &root_cause, true, executed_commands, outcome_note),
            TurnOutcome::Recovered {
                recovery_root_cause,
                recovery_commands,
            } => self.record_turn(
                query,
                &recovery_root_cause,
                true,
                recovery_commands,
                Some("auto-recovered after mid-plan error".to_string()),
            ),
            TurnOutcome::Failed {
                root_cause,
                executed_commands,
                failed_cmd,
                error,
            } => {
                let note = match failed_cmd {
                    Some(cmd) => format!("failed at `{cmd}`: {error}"),
                    None => error,
                };
                self.record_turn(query, &root_cause, false, executed_commands, Some(note));
            }
            TurnOutcome::Skipped {
                root_cause,
                outcome_note,
            } => self.record_turn(query, &root_cause, false, Vec::new(), outcome_note),
            TurnOutcome::Replied {
                reply,
                outcome_note,
            } => self.record_turn(query, &reply, false, Vec::new(), outcome_note),
            TurnOutcome::ConflictsResolved {
                resolved_count,
                outcome_note,
            } => self.record_turn(
                query,
                &format!("Resolved {resolved_count} conflicted file(s)"),
                resolved_count > 0,
                vec!["batch 3-way AI conflict synthesis".to_string()],
                outcome_note,
            ),
            TurnOutcome::ClarificationUnresolved
            | TurnOutcome::SetupNeeded
            | TurnOutcome::Cancelled => {}
        }

        println!();
        Ok(())
    }

    fn record_turn(
        &mut self,
        query: &str,
        response_summary: &str,
        executed: bool,
        commands_executed: Vec<String>,
        outcome_note: Option<String>,
    ) {
        if self.turns.len() >= MAX_SESSION_TURNS {
            self.turns.pop_front();
        }
        let turn = SessionTurn {
            user_prompt: query.to_string(),
            assistant_response: response_summary.to_string(),
            executed,
            commands_executed,
            outcome_note,
        };
        if let Err(e) = self.engine.save_session_turn(&self.repo_path, &turn) {
            tracing::warn!("Failed to persist REPL turn to ledger: {e}");
        }
        self.turns.push_back(turn);
    }

    fn print_help(&self) {
        println!("\n  {} Interactive Co-Pilot Capabilities:", "💬".cyan().bold());
        println!("    {} Diagnose & resolve rebase, merge, or tracking issues", "• Describe problem:".bold());
        println!("    {} Edit & test repo files via escalated model (opt-in)", "• edit <request>:  ".bold());
        println!("    {} Explain what a command does", "• explain <cmd>:   ".bold());
        println!("    {} Split uncommitted changes into atomic commits", "• split [--dry-run]:".bold());
        println!("    {} Audit active branch before opening PR", "• pr-ready:        ".bold());
        println!("    {} Hunt for lost or dangling commits", "• recover:         ".bold());
        println!("    {} Show repository health status", "• status:          ".bold());
        println!("    {} Undo last mutating tsugi action", "• undo:            ".bold());
        println!("    {} Clear persisted chat history for this repo", "• clear:           ".bold());
        println!("    {} Exit the interactive session\n", "• exit / quit:     ".bold());
    }
}
