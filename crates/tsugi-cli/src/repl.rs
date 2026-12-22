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
    backend_client::infer_protocol,
    explain::explain_command,
    formatter,
    types::{HeadState, SessionTurn},
    AgentPlanOutcome, ClarificationContext, RecoveryExecutionOutcome, TerminalObserver,
    TsugiEngine,
};

const MAX_SESSION_TURNS: usize = 10;

pub struct ReplSession {
    repo_path: PathBuf,
    engine: TsugiEngine,
    turns: VecDeque<SessionTurn>,
}

impl ReplSession {
    pub fn new(repo_path: PathBuf, engine: TsugiEngine) -> Self {
        if let Some(ref merge_base) = engine.config().merge_api_base
            && !merge_base.trim().is_empty()
        {
            let proto = infer_protocol(merge_base, engine.config().merge_protocol);
            let model = engine
                .config()
                .merge_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("default");
            println!(
                "  {} Hybrid merge/repair escalation: {} ({:?}) at {}",
                "🔀".cyan(),
                model.cyan(),
                proto,
                merge_base.dimmed()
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
        Self {
            repo_path,
            engine,
            turns: VecDeque::with_capacity(MAX_SESSION_TURNS),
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
                    let pushed_last = self
                        .engine
                        .history(Some(&self.repo_path.to_string_lossy()), 1)
                        .ok()
                        .and_then(|ops| ops.into_iter().next())
                        .is_some_and(|op| op.commands_executed.contains("git push"));
                    match self.engine.undo(&self.repo_path) {
                        Ok(Some(snap)) => {
                            println!("  {} Restored repository to pre-fix state ({})", "✔".green().bold(), snap.head_sha[..7.min(snap.head_sha.len())].yellow());
                            if pushed_last {
                                println!("  {} Note: local branches/files were restored, but remote `git push` changes must be reverted separately if needed.", "⚠".yellow());
                            }
                        }
                        Ok(None) => println!("  {} No snapshots available to restore.", "ℹ".cyan()),
                        Err(e) => eprintln!("  {} Undo failed: {}", "✖".red(), e),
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

            // Handle explain prefix
            if query.starts_with("explain") {
                let target = query.trim_start_matches("explain").trim();
                match explain_command(target, None, self.engine.config()) {
                    Ok(explanation) => println!("\n  {} {}\n", "💡".cyan(), explanation),
                    Err(e) => eprintln!("\n  {} {}\n", "✖".red().bold(), e),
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
        let history: Vec<SessionTurn> = self.turns.iter().cloned().collect();
        let mut outcome_note_prefix: Option<String> = None;
        let mut plan_outcome = crate::spinner::with_spinner(true, "Thinking...", || {
            self.engine.plan_agentic(&self.repo_path, query, &history)
        })?;

        if let AgentPlanOutcome::ClarificationNeeded { question, .. } = plan_outcome {
            println!("\n  {} {}", "❓ Clarification needed:".yellow().bold(), question);
            print!("  {} ", "Your answer:".cyan().bold());
            io::stdout().flush().ok();
            let mut clar_ans = String::new();
            io::stdin().read_line(&mut clar_ans)?;
            let clar = ClarificationContext {
                question: question.clone(),
                answer: clar_ans.trim().to_string(),
            };
            outcome_note_prefix = Some(format!("clarified: {}", clar.answer));
            plan_outcome = crate::spinner::with_spinner(true, "Thinking...", || {
                self.engine.plan_agentic_after_clarification(
                    &self.repo_path,
                    query,
                    &clar,
                    &history,
                )
            })?;
        }

        match plan_outcome {
            AgentPlanOutcome::Ready { plan, observations } => {
                if !observations.is_empty() {
                    println!(
                        "  {} Agent gathered {} read-only inspection observation(s).",
                        "🔎".cyan(),
                        observations.len()
                    );
                }
                println!();
                formatter::print_plan(&plan);

                print!("\n  {} ", "Execute this resolution plan? [y/N/explain]:".yellow().bold());
                io::stdout().flush().ok();

                let mut answer = String::new();
                io::stdin().read_line(&mut answer)?;
                let ans = answer.trim().to_lowercase();

                if ans == "explain" {
                    let state = self.engine.probe(&self.repo_path).ok();
                    println!("\n  {} Detailed Plan Breakdown:", "📖".cyan());
                    for (i, step) in plan.execution_steps.iter().enumerate() {
                        let exp = explain_command(&step.cmd, state.as_ref(), self.engine.config())?;
                        println!("    [{}] `{}`\n        -> {}\n        -> {}", i + 1, step.cmd.green(), step.explanation.dimmed(), exp.cyan());
                    }

                    print!("\n  {} ", "Proceed with execution now? [y/N]:".yellow().bold());
                    io::stdout().flush().ok();
                    answer.clear();
                    io::stdin().read_line(&mut answer)?;
                }

                if matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
                    println!("\n{}", "─── Executing ─────────────────────────────".dimmed());
                    let observer = TerminalObserver::new(true);
                    match self.engine.execute_with_recovery(&self.repo_path, &plan, query, &observer) {
                        Ok(RecoveryExecutionOutcome::Completed { executed_commands, .. }) => {
                            println!("\n  {} Resolution complete ({} steps executed)!", "✔".green().bold(), executed_commands.len());
                            self.record_turn(query, &plan.root_cause, true, executed_commands, outcome_note_prefix);
                        }
                        Ok(RecoveryExecutionOutcome::Recovered { recovery_plan, recovery_commands, .. }) => {
                            println!(
                                "\n  {} Recovered via `{}` ({} steps)!",
                                "✔".green().bold(),
                                recovery_plan.root_cause.cyan(),
                                recovery_commands.len()
                            );
                            self.record_turn(
                                query,
                                &recovery_plan.root_cause,
                                true,
                                recovery_commands,
                                Some("auto-recovered after mid-plan error".to_string()),
                            );
                        }
                        Ok(RecoveryExecutionOutcome::FailedWithSnapshot { executed_commands, failed_cmd, error, .. }) => {
                            eprintln!("\n  {} Step `{failed_cmd}` failed: {error} (type `undo` to restore)", "✖".red().bold());
                            self.record_turn(
                                query,
                                &plan.root_cause,
                                false,
                                executed_commands,
                                Some(format!("failed at `{failed_cmd}`: {error}")),
                            );
                        }
                        Err(e) => {
                            eprintln!("\n  {} Execution error: {}", "✖".red().bold(), e);
                            self.record_turn(
                                query,
                                &plan.root_cause,
                                false,
                                Vec::new(),
                                Some(e.to_string()),
                            );
                        }
                    }
                } else {
                    println!("  {} Execution skipped.", "✖".dimmed());
                    self.record_turn(query, &plan.root_cause, false, Vec::new(), Some("skipped by user".to_string()));
                }
            }
            AgentPlanOutcome::Reply { reply, observations, .. } => {
                if !observations.is_empty() {
                    println!(
                        "  {} Agent gathered {} read-only inspection observation(s).",
                        "🔎".cyan(),
                        observations.len()
                    );
                }
                println!("\n  {} {}\n", "💬".cyan(), reply);
                self.record_turn(
                    query,
                    &reply,
                    false,
                    Vec::new(),
                    outcome_note_prefix.or_else(|| Some("direct reply".to_string())),
                );
            }
            AgentPlanOutcome::ResolveConflicts { files, .. } => {
                let state = self.engine.probe(&self.repo_path)?;
                let target_opt = if files.is_empty() { None } else { Some(files.as_slice()) };
                let resolved = crate::conflict_ui::resolve_all_conflicts_with_ai(
                    &self.engine,
                    &self.repo_path,
                    &state,
                    target_opt,
                    false,
                )?;
                if resolved > 0 {
                    println!(
                        "\n  {} Resolved {} conflicted file(s). You can now ask me to continue or commit the operation.",
                        "✔".green().bold(),
                        resolved
                    );
                }
                self.record_turn(
                    query,
                    &format!("Resolved {resolved} conflicted file(s)"),
                    resolved > 0,
                    vec!["batch 3-way AI conflict synthesis".to_string()],
                    outcome_note_prefix,
                );
            }
            AgentPlanOutcome::ClarificationNeeded { question, .. } => {
                println!("  {} Clarification still unresolved: {}", "✖".yellow(), question);
            }
            AgentPlanOutcome::SetupNeeded => {
                formatter::print_setup_needed();
            }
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
        self.turns.push_back(SessionTurn {
            user_prompt: query.to_string(),
            assistant_response: response_summary.to_string(),
            executed,
            commands_executed,
            outcome_note,
        });
    }

    fn print_help(&self) {
        println!("\n  {} Interactive Co-Pilot Capabilities:", "💬".cyan().bold());
        println!("    {} Diagnose & resolve rebase, merge, or tracking issues", "• Describe problem:".bold());
        println!("    {} Explain what a command does", "• explain <cmd>:   ".bold());
        println!("    {} Split uncommitted changes into atomic commits", "• split [--dry-run]:".bold());
        println!("    {} Audit active branch before opening PR", "• pr-ready:        ".bold());
        println!("    {} Hunt for lost or dangling commits", "• recover:         ".bold());
        println!("    {} Show repository health status", "• status:          ".bold());
        println!("    {} Undo last mutating tsugi action", "• undo:            ".bold());
        println!("    {} Exit the interactive session\n", "• exit / quit:     ".bold());
    }
}
