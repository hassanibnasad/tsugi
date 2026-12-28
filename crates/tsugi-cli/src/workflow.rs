//! # Shared Interactive Fix, REPL Turn & Undo Workflow
//!
//! Deepens CLI and REPL orchestration behind a single `InteractionAdapter` seam so
//! `tsugi fix`, `tsugi chat`, and `tsugi undo` share identical guardrail policy,
//! conflict resolution menus, lazy setup, clarification loops, step-level confirmation,
//! and remote `git push` undo warnings.

use std::io::{self, Write};
use std::path::Path;

use anyhow::{Context, Result};
use colored::Colorize;

use tsugi_core::{
    config::load_config,
    formatter,
    types::{
        AgentObservation, ConflictType, RepoState, ResolutionPlan, RiskTier, SessionTurn,
        SnapshotRecord,
    },
    AgentPlanOutcome, ClarificationContext, EditSessionOutcome, EditSessionSummary,
    ExecutionObserver, RecoveryExecutionOutcome, TerminalObserver, TsugiEngine,
};

use crate::{conflict_ui, setup, spinner, validate_auto_confirm_policy};

/// Options controlling a single fix / conversational turn execution.
#[derive(Debug, Clone, Copy, Default)]
pub struct FixTurnOptions {
    pub auto_confirm: bool,
    pub force_dangerous: bool,
    pub json_output: bool,
    pub offer_conflict_menu: bool,
    pub offer_lazy_setup: bool,
    pub allow_explain_choice: bool,
    pub is_repl: bool,
    pub allow_file_edits: bool,
}

/// User decision at plan confirmation time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanApproval {
    Approve,
    Decline,
}

/// Structured outcome of a single `run_fix_turn` call (used by `ReplSession` for history).
#[derive(Debug, Clone)]
pub enum TurnOutcome {
    Completed {
        root_cause: String,
        executed_commands: Vec<String>,
        outcome_note: Option<String>,
    },
    Recovered {
        recovery_root_cause: String,
        recovery_commands: Vec<String>,
    },
    Failed {
        root_cause: String,
        executed_commands: Vec<String>,
        failed_cmd: Option<String>,
        error: String,
    },
    Skipped {
        root_cause: String,
        outcome_note: Option<String>,
    },
    Replied {
        reply: String,
        outcome_note: Option<String>,
    },
    ConflictsResolved {
        resolved_count: usize,
        outcome_note: Option<String>,
    },
    ClarificationUnresolved,
    SetupNeeded,
    Cancelled,
}

/// Seam separating workflow orchestration from terminal I/O and scripted tests.
pub trait InteractionAdapter {
    fn on_diagnosis(&mut self, _state: &RepoState) {}
    fn on_observations(&mut self, _count: usize) {}
    fn on_plan(&mut self, _plan: &ResolutionPlan) {}
    fn on_reply(&mut self, _thought: &str, _reply: &str, _observations: &[AgentObservation]) {}
    fn on_info(&mut self, _msg: &str) {}
    fn on_error(&mut self, _msg: &str) {}
    fn on_setup_needed(&mut self, _show_fix_hint: bool) {}
    fn use_spinner(&self) -> bool {
        false
    }
    /// Interactive per-file conflict menu; returns `Ok(None)` if user cancelled, `Ok(Some(n))` otherwise.
    fn run_conflict_menu(
        &mut self,
        engine: &TsugiEngine,
        repo_path: &Path,
        state: &mut RepoState,
        auto_confirm: bool,
    ) -> Result<Option<usize>>;
    fn resolve_conflicts_with_ai(
        &mut self,
        engine: &TsugiEngine,
        repo_path: &Path,
        state: &RepoState,
        files: &[String],
        auto_confirm: bool,
    ) -> Result<usize>;
    fn ask_clarification(&mut self, question: &str) -> Result<Option<String>>;
    fn offer_lazy_setup(&mut self) -> Result<Option<TsugiEngine>>;
    fn confirm_plan(
        &mut self,
        plan: &ResolutionPlan,
        repo_path: &Path,
        engine: &TsugiEngine,
        allow_explain: bool,
        requires_plan_confirm: bool,
    ) -> Result<PlanApproval>;
    fn on_execution_start(&mut self) {}
    fn on_execution_complete(&mut self, _executed_count: usize, _is_repl: bool) {}
    fn on_execution_recovered(&mut self, _root_cause: &str, _step_count: usize, _is_repl: bool) {}
    fn on_execution_failed(&mut self, _failed_cmd: &str, _error: &str, _is_repl: bool) {}
    fn confirm_undo(&mut self, snap: &SnapshotRecord) -> Result<bool>;
    fn on_undo_result(&mut self, snap: &SnapshotRecord, pushed_last: bool);
    fn on_no_undo_snapshot(&mut self);
    fn make_observer(&self, auto_confirm: bool) -> Box<dyn ExecutionObserver>;
    fn confirm_file_edits(&mut self, _summary: &EditSessionSummary) -> Result<bool> {
        Ok(false)
    }
}

/// Production terminal adapter using ANSI output, spinner feedback, and stdin prompts.
pub struct TerminalAdapter {
    use_spinner: bool,
}

impl TerminalAdapter {
    pub fn new(use_spinner: bool) -> Self {
        Self { use_spinner }
    }
}

impl InteractionAdapter for TerminalAdapter {
    fn on_diagnosis(&mut self, state: &RepoState) {
        formatter::print_diagnosis(state);
    }

    fn on_observations(&mut self, count: usize) {
        if count > 0 {
            println!(
                "  {} Agent gathered {} read-only inspection observation(s).",
                "🔎".cyan(),
                count
            );
        }
    }

    fn on_plan(&mut self, plan: &ResolutionPlan) {
        println!();
        formatter::print_plan(plan);
    }

    fn on_reply(&mut self, _thought: &str, reply: &str, observations: &[AgentObservation]) {
        self.on_observations(observations.len());
        println!("\n  {} {}\n", "💬".cyan(), reply);
    }

    fn on_info(&mut self, msg: &str) {
        println!("  {msg}");
    }

    fn on_error(&mut self, msg: &str) {
        eprintln!("\n  {} {msg}", "✖".red().bold());
    }

    fn on_setup_needed(&mut self, show_fix_hint: bool) {
        formatter::print_setup_needed();
        if show_fix_hint {
            println!(
                "\n  {} Tier-0 fast-path couldn't match this issue. A local AI model is needed.",
                "Hint:".cyan().bold()
            );
            println!(
                "  Run {} to set up the AI engine.",
                "tsugi setup".white().bold()
            );
        }
    }

    fn use_spinner(&self) -> bool {
        self.use_spinner
    }

    fn run_conflict_menu(
        &mut self,
        engine: &TsugiEngine,
        repo_path: &Path,
        state: &mut RepoState,
        auto_confirm: bool,
    ) -> Result<Option<usize>> {
        let initial_conflicts = state.conflicts.clone();
        let mut resolved_count = 0usize;
        for conflict in &initial_conflicts {
            let is_tree_only = matches!(
                conflict.conflict_type,
                ConflictType::DeletedByUs | ConflictType::DeletedByThem
            ) && conflict.primary_hunk.is_none();

            match conflict_ui::prompt_conflict_resolution(conflict)? {
                conflict_ui::ConflictChoice::KeepOurs => {
                    if is_tree_only {
                        conflict_ui::resolve_tree_conflict(repo_path, &conflict.path, false)?;
                    } else {
                        conflict_ui::resolve_with_checkout(repo_path, &conflict.path, true)?;
                    }
                    resolved_count += 1;
                }
                conflict_ui::ConflictChoice::KeepTheirs => {
                    conflict_ui::resolve_with_checkout(repo_path, &conflict.path, false)?;
                    resolved_count += 1;
                }
                conflict_ui::ConflictChoice::AcceptDeletion => {
                    conflict_ui::resolve_tree_conflict(repo_path, &conflict.path, true)?;
                    resolved_count += 1;
                }
                conflict_ui::ConflictChoice::LetAiResolve => {
                    *state = engine.probe(repo_path)?;
                    let resolved = conflict_ui::resolve_all_conflicts_with_ai(
                        engine,
                        repo_path,
                        state,
                        None,
                        auto_confirm,
                    )?;
                    resolved_count += resolved;
                    break;
                }
                conflict_ui::ConflictChoice::Cancel => {
                    println!("  {} Conflict resolution cancelled.", "✖".red());
                    return Ok(None);
                }
            }
        }
        Ok(Some(resolved_count))
    }

    fn resolve_conflicts_with_ai(
        &mut self,
        engine: &TsugiEngine,
        repo_path: &Path,
        state: &RepoState,
        files: &[String],
        auto_confirm: bool,
    ) -> Result<usize> {
        let target_opt = if files.is_empty() { None } else { Some(files) };
        conflict_ui::resolve_all_conflicts_with_ai(engine, repo_path, state, target_opt, auto_confirm)
    }

    fn ask_clarification(&mut self, question: &str) -> Result<Option<String>> {
        println!("\n  {} {}", "❓ Clarification needed:".yellow().bold(), question);
        print!("  {} ", "Your answer:".cyan().bold());
        io::stdout().flush().ok();
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        Ok(Some(answer.trim().to_string()))
    }

    fn offer_lazy_setup(&mut self) -> Result<Option<TsugiEngine>> {
        if setup::ensure_model_lazy()? {
            let reloaded_config = load_config().context("Failed to reload configuration")?;
            Ok(Some(TsugiEngine::new(reloaded_config)?))
        } else {
            Ok(None)
        }
    }

    fn confirm_plan(
        &mut self,
        plan: &ResolutionPlan,
        repo_path: &Path,
        engine: &TsugiEngine,
        allow_explain: bool,
        requires_plan_confirm: bool,
    ) -> Result<PlanApproval> {
        if requires_plan_confirm {
            println!(
                "\n  {} {}",
                "⚠".yellow(),
                "This operation is classified as dangerous. Review the plan above carefully.".yellow()
            );
        }

        let prompt = if allow_explain {
            "Execute this resolution plan? [y/N/explain]:"
        } else {
            "Proceed with execution? [y/N]:"
        };
        print!("  {} ", prompt.yellow().bold());
        io::stdout().flush().ok();

        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        let trimmed = input.trim().to_lowercase();

        if allow_explain && trimmed == "explain" {
            let state = engine.probe(repo_path).ok();
            println!("\n  {} Detailed Plan Breakdown:", "📖".cyan());
            for (i, step) in plan.execution_steps.iter().enumerate() {
                let exp = engine.explain_command(&step.cmd, state.as_ref())?;
                println!(
                    "    [{}] `{}`\n        -> {}\n        -> {}",
                    i + 1,
                    step.cmd.green(),
                    step.explanation.dimmed(),
                    exp.cyan()
                );
            }
            print!("\n  {} ", "Proceed with execution now? [y/N]:".yellow().bold());
            io::stdout().flush().ok();
            input.clear();
            io::stdin().read_line(&mut input)?;
        }

        if matches!(input.trim().to_lowercase().as_str(), "y" | "yes") {
            Ok(PlanApproval::Approve)
        } else {
            Ok(PlanApproval::Decline)
        }
    }

    fn on_execution_start(&mut self) {
        println!("\n{}", "─── Executing ─────────────────────────────".dimmed());
    }

    fn on_execution_complete(&mut self, executed_count: usize, is_repl: bool) {
        if is_repl {
            println!(
                "\n  {} Resolution complete ({} steps executed)!",
                "✔".green().bold(),
                executed_count
            );
        } else {
            println!(
                "\n  {} {}",
                "✔".green().bold(),
                "Resolution complete!".green().bold()
            );
        }
    }

    fn on_execution_recovered(&mut self, root_cause: &str, step_count: usize, is_repl: bool) {
        if is_repl {
            println!(
                "\n  {} Recovered via `{}` ({} steps)!",
                "✔".green().bold(),
                root_cause.cyan(),
                step_count
            );
        } else {
            println!(
                "\n  {} Recovered from mid-plan error using: {}",
                "✔".green().bold(),
                root_cause.cyan()
            );
        }
    }

    fn on_execution_failed(&mut self, failed_cmd: &str, error: &str, is_repl: bool) {
        let hint = if is_repl {
            "type `undo` to restore"
        } else {
            "run `tsugi undo` to restore pre-fix state"
        };
        eprintln!(
            "\n  {} Step `{failed_cmd}` failed: {error} ({hint})",
            "✖".red().bold()
        );
    }

    fn confirm_undo(&mut self, snap: &SnapshotRecord) -> Result<bool> {
        println!(
            "\n  {} Restoring to: {} ({})",
            "↩".yellow(),
            snap.head_sha[..7.min(snap.head_sha.len())].white().bold(),
            snap.plan_summary.dimmed()
        );
        print!("  {} ", "Confirm undo? [y/N]:".yellow().bold());
        io::stdout().flush().ok();
        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        if matches!(input.trim().to_lowercase().as_str(), "y" | "yes") {
            Ok(true)
        } else {
            println!("  {} Cancelled", "✖".red().bold());
            Ok(false)
        }
    }

    fn on_undo_result(&mut self, snap: &SnapshotRecord, pushed_last: bool) {
        formatter::print_undo_result(true, &snap.plan_summary);
        if pushed_last {
            println!(
                "  {} Note: local branches/files were restored, but remote `git push` changes must be reverted separately if needed.",
                "⚠".yellow()
            );
        }
    }

    fn on_no_undo_snapshot(&mut self) {
        println!("\n  {} No snapshots available for undo.", "ℹ".cyan());
        println!("  tsugi only stores snapshots for mutating operations.");
    }

    fn make_observer(&self, auto_confirm: bool) -> Box<dyn ExecutionObserver> {
        Box::new(TerminalObserver::new(auto_confirm))
    }

    fn confirm_file_edits(&mut self, summary: &EditSessionSummary) -> Result<bool> {
        println!(
            "\n  {} Escalated File Edits Preview ({})",
            "📝".cyan().bold(),
            summary.endpoint_model.cyan()
        );
        for file in &summary.files {
            let tag = if file.created { "new file" } else { "modified" };
            println!(
                "\n  {} {} ({})",
                "·".dimmed(),
                file.path.white().bold(),
                tag.dimmed()
            );
            if !file.diff_preview.is_empty() {
                println!(
                    "  {}",
                    "┌── Diff Preview ────────────────────────────────".dimmed()
                );
                for line in &file.diff_preview {
                    if line.starts_with('-') {
                        println!("  {} {}", "│".dimmed(), line.red());
                    } else if line.starts_with('+') {
                        println!("  {} {}", "│".dimmed(), line.green());
                    } else {
                        println!("  {} {}", "│".dimmed(), line);
                    }
                }
                println!("  {}", "└──".dimmed());
            }
        }

        if let Some(ref cmd) = summary.verification_command {
            let status_str = if summary.verification_passed {
                "passed".green().bold().to_string()
            } else {
                "failed".red().bold().to_string()
            };
            println!(
                "\n  {} Verification `{}`: {} (repair iterations: {})",
                "🧪".cyan(),
                cmd.white().bold(),
                status_str,
                summary.repair_iterations_used
            );
            if let Some(ref tail) = summary.verification_output_tail
                && !tail.trim().is_empty()
            {
                for line in tail.lines().take(12) {
                    println!("    {}", line.dimmed());
                }
            }
        } else {
            println!(
                "\n  {} Verification: {}",
                "🧪".dimmed(),
                "none configured or detected".dimmed()
            );
        }

        print!(
            "\n  {} ",
            "Apply these file edits? [y/N]:".yellow().bold()
        );
        io::stdout().flush().ok();
        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        Ok(matches!(input.trim().to_lowercase().as_str(), "y" | "yes"))
    }
}

fn handle_resolve_conflicts(
    engine: &TsugiEngine,
    repo_path: &Path,
    state: &RepoState,
    files: &[String],
    opts: FixTurnOptions,
    outcome_note: Option<String>,
    adapter: &mut dyn InteractionAdapter,
) -> Result<TurnOutcome> {
    if opts.json_output {
        anyhow::bail!(
            "Active conflicts require interactive or AI 3-way resolution in: {:?}",
            files
        );
    }
    let resolved = adapter.resolve_conflicts_with_ai(
        engine,
        repo_path,
        state,
        files,
        opts.auto_confirm,
    )?;
    if resolved > 0 {
        let msg = if opts.is_repl {
            format!(
                "{} Resolved {} conflicted file(s). You can now ask me to continue or commit the operation.",
                "✔".green().bold(),
                resolved
            )
        } else {
            format!(
                "{} AI conflict synthesis resolved {} file(s). Run `tsugi fix` to continue ongoing operation.",
                "✔".green().bold(),
                resolved
            )
        };
        adapter.on_info(&msg);
    } else {
        adapter.on_info(&format!(
            "{} No conflicts resolved (skipped or cancelled).",
            "·".dimmed()
        ));
    }
    Ok(TurnOutcome::ConflictsResolved {
        resolved_count: resolved,
        outcome_note,
    })
}

/// Shared execution workflow for both `tsugi fix` and `ReplSession::handle_turn`.
pub fn run_fix_turn(
    engine: &TsugiEngine,
    repo_path: &Path,
    user_intent: &str,
    session_history: &[SessionTurn],
    opts: FixTurnOptions,
    adapter: &mut dyn InteractionAdapter,
) -> Result<TurnOutcome> {
    let mut state = engine
        .probe(repo_path)
        .context("Failed to probe repository state")?;

    if !opts.json_output && !opts.is_repl {
        adapter.on_diagnosis(&state);
    }

    let mut resolved_conflicts_first = false;
    if opts.offer_conflict_menu && !opts.auto_confirm && !opts.json_output && !state.conflicts.is_empty() {
        let Some(resolved_count) =
            adapter.run_conflict_menu(engine, repo_path, &mut state, opts.auto_confirm)?
        else {
            return Ok(TurnOutcome::Cancelled);
        };
        state = engine.probe(repo_path)?;
        if !state.conflicts.is_empty() {
            adapter.on_info(&format!(
                "{} Resolved {} file(s); {} conflicted file(s) still remain.",
                "ℹ".cyan(),
                resolved_count,
                state.conflicts.len()
            ));
            return Ok(TurnOutcome::ConflictsResolved {
                resolved_count,
                outcome_note: None,
            });
        }
        resolved_conflicts_first = resolved_count > 0;
    } else if opts.offer_conflict_menu
        && opts.auto_confirm
        && !opts.json_output
        && !state.conflicts.is_empty()
        && user_intent.trim().is_empty()
    {
        let resolved =
            adapter.resolve_conflicts_with_ai(engine, repo_path, &state, &[], true)?;
        state = engine.probe(repo_path)?;
        if !state.conflicts.is_empty() {
            adapter.on_info(&format!(
                "{} Resolved {} file(s); {} conflicted file(s) still remain.",
                "ℹ".cyan(),
                resolved,
                state.conflicts.len()
            ));
            return Ok(TurnOutcome::ConflictsResolved {
                resolved_count: resolved,
                outcome_note: None,
            });
        }
        if state.ongoing_operation.is_none() {
            adapter.on_info(&format!(
                "{} Resolved and staged {} conflicted file(s).",
                "✔".green().bold(),
                resolved
            ));
            return Ok(TurnOutcome::ConflictsResolved {
                resolved_count: resolved,
                outcome_note: None,
            });
        }
        resolved_conflicts_first = resolved > 0;
    }

    // Keep empty intent empty after resolving all conflicts so `plan_agentic` routes
    // straight to deterministic Tier-0 continuation (`git commit --no-edit` / `--continue`)
    // instead of invoking the local 1.5B LLM unnecessarily.
    let _ = resolved_conflicts_first;
    let effective_intent = user_intent;

    if opts.allow_file_edits && !effective_intent.trim().is_empty() && state.conflicts.is_empty() {
        if opts.json_output {
            anyhow::bail!(
                "Permissioned non-Git file edit mode is interactive and does not support `--json`."
            );
        }
        validate_auto_confirm_policy(
            RiskTier::MutatingSafe,
            false,
            opts.auto_confirm,
            opts.force_dangerous,
        )?;
        let edit_outcome = engine.run_permissioned_edit_session(
            repo_path,
            effective_intent,
            opts.allow_file_edits,
            session_history,
            |summary| {
                if opts.auto_confirm {
                    Ok(true)
                } else {
                    adapter.confirm_file_edits(summary).map_err(|e| {
                        tsugi_core::types::TsugiError::ExecutionFailed {
                            cmd: "confirm_file_edits".to_string(),
                            reason: e.to_string(),
                        }
                    })
                }
            },
        )?;

        return match edit_outcome {
            EditSessionOutcome::NoChanges { note } => {
                adapter.on_reply("No file edits required", &note, &[]);
                Ok(TurnOutcome::Replied {
                    reply: note,
                    outcome_note: Some("edit session made no changes".to_string()),
                })
            }
            EditSessionOutcome::Applied { summary } => {
                let verify_note = summary
                    .verification_command
                    .as_ref()
                    .map(|c| format!(" (verified via `{c}`)"))
                    .unwrap_or_default();
                let hint = if opts.is_repl {
                    "type `undo` to revert"
                } else {
                    "run `tsugi undo` to revert"
                };
                adapter.on_info(&format!(
                    "{} Applied {} file edit(s){verify_note} ({hint}).",
                    "✔".green().bold(),
                    summary.files.len()
                ));
                Ok(TurnOutcome::Completed {
                    root_cause: format!("Applied {} file edit(s)", summary.files.len()),
                    executed_commands: summary
                        .files
                        .iter()
                        .map(|f| format!("edit:{}", f.path))
                        .collect(),
                    outcome_note: summary
                        .verification_command
                        .map(|c| format!("verified via `{c}`")),
                })
            }
            EditSessionOutcome::RolledBack { summary } => {
                adapter.on_info(&format!(
                    "{} Declined {} file edit(s); SafetyVault rolled back all changes.",
                    "✖".red().bold(),
                    summary.files.len()
                ));
                Ok(TurnOutcome::Skipped {
                    root_cause: format!("Declined {} file edit(s)", summary.files.len()),
                    outcome_note: Some("rolled back by user".to_string()),
                })
            }
        };
    }

    let progress_label = if opts.is_repl {
        "Thinking..."
    } else {
        "Analyzing repository & planning..."
    };
    let mut outcome_note_prefix: Option<String> = None;
    let mut plan_outcome = spinner::with_spinner(adapter.use_spinner(), progress_label, || {
        engine.plan_agentic(repo_path, effective_intent, session_history)
    })?;

    if let AgentPlanOutcome::ClarificationNeeded { ref question, .. } = plan_outcome {
        if opts.auto_confirm || opts.json_output {
            adapter.on_info(&format!(
                "{} {}",
                "❓ Clarification needed:".yellow().bold(),
                question
            ));
            return Ok(TurnOutcome::ClarificationUnresolved);
        }
        let Some(answer) = adapter.ask_clarification(question)? else {
            return Ok(TurnOutcome::Cancelled);
        };
        let clar = ClarificationContext {
            question: question.clone(),
            answer: answer.clone(),
        };
        outcome_note_prefix = Some(format!("clarified: {answer}"));
        plan_outcome = spinner::with_spinner(
            adapter.use_spinner(),
            if opts.is_repl { "Thinking..." } else { "Planning..." },
            || {
                engine.plan_agentic_after_clarification(
                    repo_path,
                    effective_intent,
                    &clar,
                    session_history,
                )
            },
        )?;
    }

    let plan = match plan_outcome {
        AgentPlanOutcome::Ready { plan, observations } => {
            if !opts.json_output {
                adapter.on_observations(observations.len());
            }
            plan
        }
        AgentPlanOutcome::ResolveConflicts { files, .. } => {
            return handle_resolve_conflicts(
                engine,
                repo_path,
                &state,
                &files,
                opts,
                outcome_note_prefix,
                adapter,
            );
        }
        AgentPlanOutcome::Reply {
            thought,
            reply,
            observations,
        } => {
            if opts.json_output {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "action": "REPLY",
                        "thought": thought,
                        "reply": reply,
                    }))?
                );
            } else {
                adapter.on_reply(&thought, &reply, &observations);
            }
            return Ok(TurnOutcome::Replied {
                reply,
                outcome_note: outcome_note_prefix.or_else(|| Some("direct reply".to_string())),
            });
        }
        AgentPlanOutcome::ClarificationNeeded { question, .. } => {
            adapter.on_error(&format!(
                "Could not finalize plan after clarification: {question}"
            ));
            return Ok(TurnOutcome::ClarificationUnresolved);
        }
        AgentPlanOutcome::SetupNeeded => {
            if !opts.json_output
                && opts.offer_lazy_setup
                && let Some(reloaded_engine) = adapter.offer_lazy_setup()?
            {
                match reloaded_engine.plan_agentic(repo_path, effective_intent, session_history)? {
                    AgentPlanOutcome::Ready { plan, .. } => plan,
                    _ => {
                        adapter.on_setup_needed(!opts.is_repl);
                        return Ok(TurnOutcome::SetupNeeded);
                    }
                }
            } else {
                if !opts.json_output {
                    adapter.on_setup_needed(!opts.is_repl);
                }
                return Ok(TurnOutcome::SetupNeeded);
            }
        }
    };

    if opts.json_output {
        println!("{}", serde_json::to_string_pretty(&plan)?);
        return Ok(TurnOutcome::Skipped {
            root_cause: plan.root_cause,
            outcome_note: Some("json dry output".to_string()),
        });
    }

    adapter.on_plan(&plan);

    let requires_plan_confirm =
        matches!(plan.risk_tier, RiskTier::MutatingDangerous | RiskTier::HistoryRewrite)
            || plan.execution_steps.iter().any(|s| s.requires_confirmation);
    validate_auto_confirm_policy(
        plan.risk_tier,
        requires_plan_confirm,
        opts.auto_confirm,
        opts.force_dangerous,
    )?;

    let should_prompt = opts.is_repl || requires_plan_confirm;
    if should_prompt && !opts.auto_confirm {
        match adapter.confirm_plan(
            &plan,
            repo_path,
            engine,
            opts.allow_explain_choice,
            requires_plan_confirm,
        )? {
            PlanApproval::Approve => {}
            PlanApproval::Decline => {
                adapter.on_info(&format!("{} Aborted", "✖".red().bold()));
                return Ok(TurnOutcome::Skipped {
                    root_cause: plan.root_cause,
                    outcome_note: Some("skipped by user".to_string()),
                });
            }
        }
    }

    adapter.on_execution_start();
    // Always honor `opts.auto_confirm` so step-level `requires_confirmation` cannot be bypassed
    // in interactive `chat` or `fix`.
    let observer = adapter.make_observer(opts.auto_confirm);
    match engine.execute_with_recovery(repo_path, &plan, effective_intent, observer.as_ref()) {
        Ok(RecoveryExecutionOutcome::Completed {
            executed_commands, ..
        }) => {
            adapter.on_execution_complete(executed_commands.len(), opts.is_repl);
            Ok(TurnOutcome::Completed {
                root_cause: plan.root_cause,
                executed_commands,
                outcome_note: outcome_note_prefix,
            })
        }
        Ok(RecoveryExecutionOutcome::Recovered {
            recovery_plan,
            recovery_commands,
            ..
        }) => {
            adapter.on_execution_recovered(
                &recovery_plan.root_cause,
                recovery_commands.len(),
                opts.is_repl,
            );
            Ok(TurnOutcome::Recovered {
                recovery_root_cause: recovery_plan.root_cause,
                recovery_commands,
            })
        }
        Ok(RecoveryExecutionOutcome::FailedWithSnapshot {
            executed_commands,
            failed_cmd,
            error,
            ..
        }) => {
            adapter.on_execution_failed(&failed_cmd, &error, opts.is_repl);
            Ok(TurnOutcome::Failed {
                root_cause: plan.root_cause,
                executed_commands,
                failed_cmd: Some(failed_cmd),
                error,
            })
        }
        Err(e) => {
            adapter.on_error(&format!("Execution error: {e}"));
            Ok(TurnOutcome::Failed {
                root_cause: plan.root_cause,
                executed_commands: Vec::new(),
                failed_cmd: None,
                error: e.to_string(),
            })
        }
    }
}

/// Shared undo workflow for both `tsugi undo` and REPL `undo`.
/// Always confirms interactively (unless `auto_confirm`) and warns on remote `git push`.
pub fn run_undo_flow(
    engine: &TsugiEngine,
    repo_path: &Path,
    auto_confirm: bool,
    adapter: &mut dyn InteractionAdapter,
) -> Result<Option<SnapshotRecord>> {
    let pushed_last = engine
        .history(Some(&repo_path.to_string_lossy()), 1)
        .ok()
        .and_then(|ops| ops.into_iter().next())
        .is_some_and(|op| op.commands_executed.contains("git push"));

    let snapshot = engine
        .latest_snapshot(repo_path)
        .context("Failed to query snapshots")?;

    let Some(snap) = snapshot else {
        adapter.on_no_undo_snapshot();
        return Ok(None);
    };

    if !auto_confirm && !adapter.confirm_undo(&snap)? {
        return Ok(None);
    }

    engine.undo(repo_path).context("Snapshot restore failed")?;
    adapter.on_undo_result(&snap, pushed_last);
    Ok(Some(snap))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;
    use tsugi_core::types::{ExecutionStep, PlanSource, TsugiConfig};
    use tsugi_core::{CapturingObserver, InferenceBackend, MockInferenceBackend, SafetyVault};

    struct ScriptedAdapter {
        approval: PlanApproval,
        file_edit_approval: bool,
        undo_confirm: bool,
        clarification: Option<String>,
        observer_auto_confirm: bool,
        captured_undo_push_warning: Arc<Mutex<Vec<bool>>>,
        captured_setup_calls: usize,
        captured_observer_auto: Arc<Mutex<Vec<bool>>>,
        captured_replies: Vec<String>,
        captured_edit_summaries: Vec<EditSessionSummary>,
    }

    impl ScriptedAdapter {
        fn new(approval: PlanApproval, undo_confirm: bool) -> Self {
            Self {
                approval,
                file_edit_approval: false,
                undo_confirm,
                clarification: Some("keep local".to_string()),
                observer_auto_confirm: false,
                captured_undo_push_warning: Arc::new(Mutex::new(Vec::new())),
                captured_setup_calls: 0,
                captured_observer_auto: Arc::new(Mutex::new(Vec::new())),
                captured_replies: Vec::new(),
                captured_edit_summaries: Vec::new(),
            }
        }
    }

    impl InteractionAdapter for ScriptedAdapter {
        fn on_reply(&mut self, _thought: &str, reply: &str, _observations: &[AgentObservation]) {
            self.captured_replies.push(reply.to_string());
        }

        fn run_conflict_menu(
            &mut self,
            _engine: &TsugiEngine,
            _repo_path: &Path,
            _state: &mut RepoState,
            _auto_confirm: bool,
        ) -> Result<Option<usize>> {
            Ok(Some(0))
        }

        fn resolve_conflicts_with_ai(
            &mut self,
            _engine: &TsugiEngine,
            _repo_path: &Path,
            _state: &RepoState,
            _files: &[String],
            _auto_confirm: bool,
        ) -> Result<usize> {
            Ok(1)
        }

        fn ask_clarification(&mut self, _question: &str) -> Result<Option<String>> {
            Ok(self.clarification.clone())
        }

        fn offer_lazy_setup(&mut self) -> Result<Option<TsugiEngine>> {
            self.captured_setup_calls += 1;
            Ok(None)
        }

        fn confirm_plan(
            &mut self,
            _plan: &ResolutionPlan,
            _repo_path: &Path,
            _engine: &TsugiEngine,
            _allow_explain: bool,
            _requires_plan_confirm: bool,
        ) -> Result<PlanApproval> {
            Ok(self.approval)
        }

        fn confirm_undo(&mut self, _snap: &SnapshotRecord) -> Result<bool> {
            Ok(self.undo_confirm)
        }

        fn on_undo_result(&mut self, _snap: &SnapshotRecord, pushed_last: bool) {
            self.captured_undo_push_warning
                .lock()
                .unwrap()
                .push(pushed_last);
        }

        fn on_no_undo_snapshot(&mut self) {}

        fn make_observer(&self, auto_confirm: bool) -> Box<dyn ExecutionObserver> {
            self.captured_observer_auto.lock().unwrap().push(auto_confirm);
            Box::new(CapturingObserver::new(self.observer_auto_confirm))
        }

        fn confirm_file_edits(&mut self, summary: &EditSessionSummary) -> Result<bool> {
            self.captured_edit_summaries.push(summary.clone());
            Ok(self.file_edit_approval)
        }
    }

    fn init_repo(dir: &Path) {
        let repo = git2::Repository::init(dir).unwrap();
        std::fs::write(dir.join("a.txt"), "hello\n").unwrap();
        let mut idx = repo.index().unwrap();
        idx.add_path(Path::new("a.txt")).unwrap();
        idx.write().unwrap();
        let tree = repo.find_tree(idx.write_tree().unwrap()).unwrap();
        let sig = git2::Signature::now("Test", "test@test.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
            .unwrap();
    }

    #[test]
    fn test_repl_mode_refuses_dangerous_auto_confirm_and_preserves_observer_flag() {
        let tmp = TempDir::new().unwrap();
        init_repo(tmp.path());

        let dangerous_plan = ResolutionPlan {
            root_cause: "Rewrite".to_string(),
            risk_tier: RiskTier::HistoryRewrite,
            execution_steps: vec![ExecutionStep {
                cmd: "git status".to_string(),
                explanation: "Step".to_string(),
                requires_confirmation: true,
            }],
            rollback_cmd: "none".to_string(),
            source: PlanSource::LlmPrimary,
            confidence: 0.9,
        };
        let vault = SafetyVault::open(&tmp.path().join("ledger.sqlite")).unwrap();
        let engine = TsugiEngine::with_components(
            TsugiConfig::default(),
            vault,
            Box::new(MockInferenceBackend::new(dangerous_plan)),
        );

        let mut adapter = ScriptedAdapter::new(PlanApproval::Approve, true);
        let err = run_fix_turn(
            &engine,
            tmp.path(),
            "rewrite branch",
            &[],
            FixTurnOptions {
                auto_confirm: true,
                force_dangerous: false,
                json_output: false,
                offer_conflict_menu: false,
                offer_lazy_setup: true,
                allow_explain_choice: true,
                is_repl: true,
                ..Default::default()
            },
            &mut adapter,
        )
        .expect_err("auto_confirm without force_dangerous must fail in REPL too");
        assert!(err.to_string().contains("force-dangerous"));

        // Interactive approval in REPL must pass auto_confirm=false (NOT hardcoded true) to observer
        let mut interactive_adapter = ScriptedAdapter::new(PlanApproval::Approve, true);
        interactive_adapter.observer_auto_confirm = true;
        let out = run_fix_turn(
            &engine,
            tmp.path(),
            "rewrite branch",
            &[],
            FixTurnOptions {
                auto_confirm: false,
                force_dangerous: false,
                json_output: false,
                offer_conflict_menu: false,
                offer_lazy_setup: true,
                allow_explain_choice: true,
                is_repl: true,
                ..Default::default()
            },
            &mut interactive_adapter,
        )
        .unwrap();
        assert!(matches!(out, TurnOutcome::Completed { .. }));
        assert_eq!(
            *interactive_adapter.captured_observer_auto.lock().unwrap(),
            vec![false]
        );
    }

    #[test]
    fn test_run_fix_turn_setup_needed_invokes_lazy_setup_and_undo_warns_on_push() {
        let tmp = TempDir::new().unwrap();
        init_repo(tmp.path());

        let vault = SafetyVault::open(&tmp.path().join("ledger.sqlite")).unwrap();
        let backend: Box<dyn InferenceBackend> =
            Box::new(MockInferenceBackend::with_default_test_plan().with_ready(false));
        let engine = TsugiEngine::with_components(TsugiConfig::default(), vault, backend);

        let mut adapter = ScriptedAdapter::new(PlanApproval::Approve, false);
        let outcome = run_fix_turn(
            &engine,
            tmp.path(),
            "some unusual issue",
            &[],
            FixTurnOptions {
                auto_confirm: false,
                force_dangerous: false,
                json_output: false,
                offer_conflict_menu: true,
                offer_lazy_setup: true,
                allow_explain_choice: true,
                is_repl: true,
                ..Default::default()
            },
            &mut adapter,
        )
        .unwrap();
        assert!(matches!(outcome, TurnOutcome::SetupNeeded));
        assert_eq!(adapter.captured_setup_calls, 1);

        // Undo decline leaves snapshot intact; undo accept warns on prior `git push`
        let snap = engine
            .create_checkpoint(tmp.path(), "Before push", RiskTier::MutatingSafe)
            .unwrap();
        let push_plan = ResolutionPlan {
            root_cause: "Push branch".to_string(),
            risk_tier: RiskTier::MutatingSafe,
            execution_steps: vec![ExecutionStep {
                cmd: "git push origin main".to_string(),
                explanation: "Push".to_string(),
                requires_confirmation: false,
            }],
            rollback_cmd: "none".to_string(),
            source: PlanSource::Tier0,
            confidence: 1.0,
        };
        #[allow(deprecated)]
        engine
            .vault()
            .record_execution(
                &tmp.path().to_string_lossy(),
                "push",
                &push_plan,
                &["git push origin main".to_string()],
                true,
                Some(&snap.id),
            )
            .unwrap();

        let declined = run_undo_flow(&engine, tmp.path(), false, &mut adapter).unwrap();
        assert!(declined.is_none());

        let mut accept_adapter = ScriptedAdapter::new(PlanApproval::Approve, true);
        let undone = run_undo_flow(&engine, tmp.path(), false, &mut accept_adapter)
            .unwrap()
            .expect("accepted undo should restore snapshot");
        assert_eq!(undone.id, snap.id);
        assert_eq!(
            *accept_adapter.captured_undo_push_warning.lock().unwrap(),
            vec![true]
        );
    }

    fn spawn_edit_mock_server(
        responses: Vec<serde_json::Value>,
    ) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            for body_json in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut content_len = 0usize;
                loop {
                    let mut hdr = String::new();
                    reader.read_line(&mut hdr).unwrap();
                    if hdr == "\r\n" || hdr == "\n" || hdr.is_empty() {
                        break;
                    }
                    if let Some(v) = hdr.to_ascii_lowercase().strip_prefix("content-length:") {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
                if content_len > 0 {
                    let mut buf = vec![0u8; content_len];
                    reader.read_exact(&mut buf).unwrap();
                }
                let body = body_json.to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(resp.as_bytes()).unwrap();
                stream.flush().ok();
            }
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn test_run_fix_turn_allow_file_edits_dispatch_approve_and_decline() {
        let tmp = TempDir::new().unwrap();
        init_repo(tmp.path());

        let tool_write = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": serde_json::Value::Null,
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {
                            "name": "write_repo_file",
                            "arguments": serde_json::json!({
                                "path": "a.txt",
                                "content": "updated\n",
                                "rationale": "update greeting"
                            }).to_string()
                        }
                    }]
                }
            }]
        });
        let tool_finish = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": serde_json::Value::Null,
                    "tool_calls": [{
                        "id": "call_2",
                        "type": "function",
                        "function": {
                            "name": "finish_repair",
                            "arguments": serde_json::json!({
                                "summary": "Updated a.txt"
                            }).to_string()
                        }
                    }]
                }
            }]
        });

        let (base_url, handle) = spawn_edit_mock_server(vec![
            tool_write.clone(),
            tool_finish.clone(),
            tool_write,
            tool_finish,
        ]);

        let cfg = TsugiConfig {
            merge_api_base: Some(base_url),
            merge_model: Some("test-edit-model".to_string()),
            auto_detect_verify_cmd: false,
            ..Default::default()
        };
        let vault = SafetyVault::open(&tmp.path().join("ledger.sqlite")).unwrap();
        let engine = TsugiEngine::with_components(
            cfg,
            vault,
            Box::new(MockInferenceBackend::with_default_test_plan()),
        );

        // 1. JSON output must be rejected cleanly in edit mode
        let mut json_adapter = ScriptedAdapter::new(PlanApproval::Approve, false);
        let json_err = run_fix_turn(
            &engine,
            tmp.path(),
            "update a.txt",
            &[],
            FixTurnOptions {
                json_output: true,
                allow_file_edits: true,
                ..Default::default()
            },
            &mut json_adapter,
        )
        .expect_err("--json must be refused in edit mode");
        assert!(json_err.to_string().contains("--json"));

        // 2. Decline rolls back a.txt to original content
        let mut decline_adapter = ScriptedAdapter::new(PlanApproval::Approve, false);
        decline_adapter.file_edit_approval = false;
        let decline_out = run_fix_turn(
            &engine,
            tmp.path(),
            "update a.txt",
            &[],
            FixTurnOptions {
                allow_file_edits: true,
                is_repl: true,
                ..Default::default()
            },
            &mut decline_adapter,
        )
        .unwrap();
        assert!(matches!(decline_out, TurnOutcome::Skipped { .. }));
        assert_eq!(decline_adapter.captured_edit_summaries.len(), 1);
        assert_eq!(decline_adapter.captured_edit_summaries[0].files[0].path, "a.txt");
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("a.txt"))
                .unwrap()
                .replace("\r\n", "\n"),
            "hello\n"
        );

        // 3. Approve persists verified edit and records SafetyVault entry
        let mut approve_adapter = ScriptedAdapter::new(PlanApproval::Approve, false);
        approve_adapter.file_edit_approval = true;
        let approve_out = run_fix_turn(
            &engine,
            tmp.path(),
            "update a.txt",
            &[],
            FixTurnOptions {
                allow_file_edits: true,
                is_repl: true,
                ..Default::default()
            },
            &mut approve_adapter,
        )
        .unwrap();
        assert!(matches!(approve_out, TurnOutcome::Completed { .. }));
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("a.txt"))
                .unwrap()
                .replace("\r\n", "\n"),
            "updated\n"
        );

        handle.join().unwrap();
    }
}
