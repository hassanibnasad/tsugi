//! # Terminal Output Formatter
//!
//! Rich, colored terminal rendering for tsugi's diagnostic output and resolution plans.
//! Designed for clarity under pressure — when a developer's Git state is broken,
//! the output must be scannable and unambiguous.

use colored::Colorize;

use crate::types::{
    AgentObservation, ClarificationContext, HeadState, PlanSource, RepoState, ResolutionPlan,
    RiskTier, SessionTurn,
};
use crate::ledger::OperationRecord;

const PLAN_SYSTEM_PROMPT: &str = r#"You are tsugi, an expert Git diagnostic and resolution engine. You receive a structured Git repository state and a user's description of their issue. You must output a JSON resolution plan.

Rules:
1. Diagnose the root cause from the repository state.
2. Classify the risk tier: READ_ONLY, MUTATING_SAFE, MUTATING_DANGEROUS, or HISTORY_REWRITE.
3. Output the minimum sequence of Git commands to resolve the issue.
4. Include a rollback command that fully reverses the operation.
5. Never use `git push --force` — always use `git push --force-with-lease`.
6. Never use `git reset --hard` without a prior backup step.
7. Prefer `git switch` over `git checkout` for branch operations.
8. Always preserve uncommitted work — stash before destructive operations."#;

/// Print the tsugi banner.
pub fn print_banner() {
    println!(
        "{}",
        r#"
  ╔═══════════════════════════════════════╗
  ║       次  tsugi  ·  Git Assistant     ║
  ╚═══════════════════════════════════════╝"#
            .cyan()
            .bold()
    );
}

/// Print a compact diagnostic summary of the repository state.
pub fn print_diagnosis(state: &RepoState) {
    println!("\n{}", "─── Diagnosis ──────────────────────────────".dimmed());

    // HEAD state
    let head_icon = match &state.head {
        HeadState::Attached { .. } => "🔗",
        HeadState::Detached { .. } => "⚡",
        HeadState::Unborn { .. } => "🌱",
    };
    println!("  {} HEAD: {}", head_icon, format!("{}", state.head).white().bold());

    // Ongoing operation
    if let Some(ref op) = state.ongoing_operation {
        println!(
            "  {} Operation: {}",
            "⚠".yellow(),
            format!("{op}").yellow().bold()
        );
    }

    // Conflicts
    if !state.conflicts.is_empty() {
        println!(
            "  {} Conflicts: {}",
            "❌".red(),
            format!("{} file(s)", state.conflicts.len()).red().bold()
        );
        for conflict in &state.conflicts {
            println!(
                "     {} {} ({})",
                "·".dimmed(),
                conflict.path.white(),
                format!("{}", conflict.conflict_type).dimmed()
            );

            if let Some(ref hunk) = conflict.primary_hunk {
                println!("       {} {}", "┌── Conflict block in".dimmed(), hunk.file_path.cyan());
                println!("       {} <<<<<<< {}", "│".dimmed(), hunk.ours_branch.yellow().bold());
                for line in &hunk.ours_content {
                    println!("       {} {}", "│".dimmed(), line.green());
                }
                println!("       {} =======", "│".dimmed());
                for line in &hunk.theirs_content {
                    println!("       {} {}", "│".dimmed(), line.red());
                }
                println!("       {} >>>>>>> {}", "│".dimmed(), hunk.theirs_branch.yellow().bold());
                println!("       {}", "└──".dimmed());
            }
        }
    }

    // Working tree summary
    let wt = &state.working_tree;
    if wt.has_changes() {
        let staged = wt.staged_new + wt.staged_modified + wt.staged_deleted + wt.staged_renamed;
        let unstaged = wt.unstaged_modified + wt.unstaged_deleted;
        let untracked = wt.untracked;

        let mut parts = Vec::new();
        if staged > 0 {
            parts.push(format!("{} staged", staged).green().to_string());
        }
        if unstaged > 0 {
            parts.push(format!("{} unstaged", unstaged).yellow().to_string());
        }
        if untracked > 0 {
            parts.push(format!("{} untracked", untracked).dimmed().to_string());
        }

        println!("  📁 Working tree: {}", parts.join(" · "));
    } else {
        println!("  📁 Working tree: {}", "clean".green());
    }

    // Tracking
    if let Some(ref tracking) = state.tracking {
        let tracking_str = if tracking.ahead > 0 && tracking.behind > 0 {
            format!(
                "{} (↑{} ↓{})",
                tracking.upstream, tracking.ahead, tracking.behind
            )
            .red()
            .to_string()
        } else if tracking.ahead > 0 {
            format!("{} (↑{})", tracking.upstream, tracking.ahead)
                .green()
                .to_string()
        } else if tracking.behind > 0 {
            format!("{} (↓{})", tracking.upstream, tracking.behind)
                .yellow()
                .to_string()
        } else {
            format!("{} (up to date)", tracking.upstream)
                .dimmed()
                .to_string()
        };
        println!("  🔀 Tracking: {tracking_str}");
    }

    // Stashes
    if state.stash_count > 0 {
        println!(
            "  📦 Stashes: {}",
            format!("{}", state.stash_count).white()
        );
    }

    // Submodules
    if !state.submodules.is_empty() {
        let uninit = state.submodules.iter().filter(|s| !s.is_initialized).count();
        let dirty = state.submodules.iter().filter(|s| s.is_dirty).count();
        if uninit > 0 || dirty > 0 {
            println!("  🧩 Submodules: {} ({} uninit, {} dirty)", state.submodules.len().to_string().yellow(), uninit, dirty);
        }
    }

    // Worktrees
    if state.worktrees.len() > 1 {
        println!("  🌲 Worktrees: {} active linked worktrees", state.worktrees.len().to_string().cyan());
    }

    // Shallow
    if state.is_shallow {
        println!("  🌱 Shallow: Truncated history clone");
    }

    // Large files
    if !state.large_files.is_empty() {
        println!("  ⚠️ Large Files: {} file(s) >5MB staged in index", state.large_files.len().to_string().yellow());
    }

    println!("{}", "────────────────────────────────────────────".dimmed());
}

/// Print a resolution plan in a clear, actionable format.
pub fn print_plan(plan: &ResolutionPlan) {
    println!("\n{}", "─── Resolution Plan ────────────────────────".dimmed());

    // Root cause
    println!(
        "  {} {}",
        "Root Cause:".white().bold(),
        plan.root_cause.white()
    );

    // Risk tier with color coding
    let risk_display = match plan.risk_tier {
        RiskTier::ReadOnly => "READ ONLY".green().bold(),
        RiskTier::MutatingSafe => "MUTATING (safe)".blue().bold(),
        RiskTier::MutatingDangerous => "⚠ MUTATING (dangerous)".yellow().bold(),
        RiskTier::HistoryRewrite => "🚨 HISTORY REWRITE".red().bold(),
    };
    println!("  {} {}", "Risk:".white().bold(), risk_display);

    // Source engine
    let source_display = match plan.source {
        PlanSource::Tier0 => "Deterministic (Tier-0)".green(),
        PlanSource::LlmPrimary => "Qwen2.5-Coder-1.5B".cyan(),
        PlanSource::LlmFallback => "Qwen3-0.6B (low-mem)".yellow(),
    };
    println!(
        "  {} {} (confidence: {:.0}%)",
        "Engine:".white().bold(),
        source_display,
        plan.confidence * 100.0
    );

    // Steps
    println!("\n  {}", "Steps:".white().bold());
    for (i, step) in plan.execution_steps.iter().enumerate() {
        let num = i + 1;
        let icon = if step.requires_confirmation {
            "⚠".yellow().to_string()
        } else if step.cmd.starts_with('#') {
            "📝".to_string()
        } else {
            "▶".green().to_string()
        };

        println!(
            "  {icon} {}: {}",
            format!("[{num}]").dimmed(),
            step.cmd.white().bold()
        );
        println!("      {}", step.explanation.dimmed());

        if step.requires_confirmation {
            println!("      {}", "↑ Requires confirmation before execution".yellow());
        }
    }

    // Rollback
    println!("\n  {} {}", "Rollback:".white().bold(), plan.rollback_cmd.dimmed());
    println!("{}", "────────────────────────────────────────────".dimmed());
}

/// Print the result of a `tsugi undo` operation.
pub fn print_undo_result(success: bool, snapshot_summary: &str) {
    if success {
        println!(
            "\n  {} {}",
            "✔ Undo successful!".green().bold(),
            format!("Restored to: {snapshot_summary}").dimmed()
        );
    } else {
        println!(
            "\n  {} {}",
            "✖ Undo failed".red().bold(),
            "Check `tsugi history` for manual recovery options".dimmed()
        );
    }
}

/// Print operation history.
pub fn print_history(operations: &[OperationRecord]) {
    if operations.is_empty() {
        println!("\n  {}", "No operations recorded yet.".dimmed());
        return;
    }

    println!("\n{}", "─── Operation History ──────────────────────".dimmed());

    for op in operations.iter() {
        let status_icon = if op.undo_triggered {
            "↩".yellow().to_string()
        } else if op.success {
            "✔".green().to_string()
        } else {
            "✖".red().to_string()
        };

        println!(
            "  {status_icon} {} {} [{}]",
            op.timestamp[..19].dimmed(), // Trim timezone for readability
            op.user_intent.white(),
            op.plan_source.dimmed()
        );
        println!(
            "    {} Risk: {} | {}",
            "·".dimmed(),
            op.risk_tier.dimmed(),
            op.repo_path.dimmed()
        );
    }

    println!("{}", "────────────────────────────────────────────".dimmed());
}

/// Print setup status.
pub fn print_setup_needed() {
    println!(
        "\n{}",
        "─── Setup Required ────────────────────────".yellow()
    );
    println!("  tsugi needs a local GGUF model to provide AI-powered resolutions.");
    println!();
    println!("  Run {} to configure:", "tsugi setup".white().bold());
    println!("    1. Download Qwen2.5-Coder-1.5B (Q4_K_M) + Qwen3-0.6B fallback");
    println!("    2. Install llama-server & llama-cli (CPU-tuned daemon)");
    println!("    3. Generate the GBNF grammar files");
    println!();
    println!(
        "  {} tsugi works without AI for common issues (Tier-0 fast-path).",
        "Note:".cyan().bold()
    );
    println!(
        "  Only complex, ambiguous cases require the AI model.",
    );
    println!("{}", "────────────────────────────────────────────".dimmed());
}

/// Format the user prompt portion (`fact_sheet`, `PREVIOUS_TURNS`, `OBSERVATIONS`,
/// `CLARIFICATION_QA`, `USER_INTENT`) with explicit history and observation caps.
pub fn build_user_prompt_with_limits(
    fact_sheet: &str,
    user_intent: &str,
    observations: &[AgentObservation],
    session_history: &[SessionTurn],
    clarification: Option<&ClarificationContext>,
    history_limit: usize,
    observation_limit: usize,
) -> String {
    let mut history_str = String::new();
    if !session_history.is_empty() && history_limit > 0 {
        history_str.push_str("\nPREVIOUS_TURNS:\n");
        for turn in session_history.iter().rev().take(history_limit).rev() {
            let cmd_info = if turn.commands_executed.is_empty() {
                String::new()
            } else {
                let label = if turn.executed { "completed" } else { "cmds" };
                format!(" [{label}: {}]", turn.commands_executed.join(" && "))
            };
            let outcome_info = turn
                .outcome_note
                .as_deref()
                .map(|n| format!(" [outcome: {n}]"))
                .unwrap_or_default();
            history_str.push_str(&format!(
                "- USER: {}\n  ASSISTANT: {}{}{}\n",
                turn.user_prompt, turn.assistant_response, cmd_info, outcome_info
            ));
        }
    }

    let mut obs_str = String::new();
    if !observations.is_empty() && observation_limit > 0 {
        obs_str.push_str("\nOBSERVATIONS:\n");
        for obs in observations.iter().rev().take(observation_limit).rev() {
            obs_str.push_str(&format!("$ {}\n{}\n", obs.cmd, obs.output.trim()));
        }
    }

    let mut clar_str = String::new();
    if let Some(c) = clarification {
        clar_str.push_str(&format!(
            "\nCLARIFICATION_QA:\n- ASSISTANT_QUESTION: {}\n  USER_ANSWER: {}\n",
            c.question.trim(),
            c.answer.trim()
        ));
    }

    format!("{fact_sheet}\n{history_str}{obs_str}{clar_str}USER_INTENT: {user_intent}")
}

/// Build `(system_prompt, user_prompt)` with configurable `history_limit` and `observation_limit`.
#[allow(clippy::too_many_arguments)]
pub fn build_prompt_parts_with_limits(
    fact_sheet: &str,
    user_intent: &str,
    observations: &[AgentObservation],
    session_history: &[SessionTurn],
    clarification: Option<&ClarificationContext>,
    use_few_shot: bool,
    history_limit: usize,
    observation_limit: usize,
) -> (String, String) {
    let system_prompt = if use_few_shot {
        format!(
            "{PLAN_SYSTEM_PROMPT}\n\nExamples:\n\
[REPO_STATE]\nHEAD: ATTACHED to feature/auth (a1b2c3d)\nONGOING_OP: NONE\nCONFLICTS: NONE\nSTAGED: +0 ~0 -0 R0 | UNSTAGED: ~0 -0 | UNTRACKED: 0\nTRACKING: origin/feature/auth (ahead 1, behind 2)\nUSER_INTENT: pull and push\n\
{{\"root_cause\":\"Local branch diverged from upstream\",\"risk_tier\":\"HISTORY_REWRITE\",\"execution_steps\":[{{\"cmd\":\"git pull --rebase origin feature/auth\",\"explanation\":\"Rebase local commit onto upstream\",\"requires_confirmation\":false}},{{\"cmd\":\"git push --force-with-lease origin feature/auth\",\"explanation\":\"Push rebased branch safely\",\"requires_confirmation\":true}}],\"rollback_cmd\":\"git reset --hard ORIG_HEAD\"}}\n\n\
[REPO_STATE]\nHEAD: DETACHED at d4e5f6a\nONGOING_OP: REBASE in progress (step 1/2) onto origin/main\nCONFLICTS: [\"src/index.ts\" (both_modified)]\nSTAGED: +0 ~0 -0 R0 | UNSTAGED: ~1 -0 | UNTRACKED: 0\nUSER_INTENT: inspect rebase conflict\n\
{{\"root_cause\":\"Active rebase conflict in src/index.ts\",\"risk_tier\":\"MUTATING_SAFE\",\"execution_steps\":[{{\"cmd\":\"git diff src/index.ts\",\"explanation\":\"Inspect conflict markers in src/index.ts before staging and continuing\",\"requires_confirmation\":false}}],\"rollback_cmd\":\"git rebase --abort\"}}"
        )
    } else {
        PLAN_SYSTEM_PROMPT.to_string()
    };

    let user_prompt = build_user_prompt_with_limits(
        fact_sheet,
        user_intent,
        observations,
        session_history,
        clarification,
        history_limit,
        observation_limit,
    );

    (system_prompt, user_prompt)
}

/// Build `(system_prompt, user_prompt)` with default 1.5B limits (`3` history turns, `5` observations).
pub fn build_prompt_parts_with_clarification(
    fact_sheet: &str,
    user_intent: &str,
    observations: &[AgentObservation],
    session_history: &[SessionTurn],
    clarification: Option<&ClarificationContext>,
    use_few_shot: bool,
) -> (String, String) {
    build_prompt_parts_with_limits(
        fact_sheet,
        user_intent,
        observations,
        session_history,
        clarification,
        use_few_shot,
        3,
        5,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_prompt_parts_with_limits_variable_caps() {
        let history: Vec<SessionTurn> = (0..12)
            .map(|i| SessionTurn {
                user_prompt: format!("prompt_{i}"),
                assistant_response: format!("resp_{i}"),
                executed: true,
                commands_executed: vec![],
                outcome_note: None,
            })
            .collect();
        let obs: Vec<AgentObservation> = (0..20)
            .map(|i| AgentObservation {
                cmd: format!("git log -{i}"),
                output: format!("out_{i}"),
            })
            .collect();

        let (_, default_user) = build_prompt_parts_with_clarification(
            "[REPO_STATE]",
            "do thing",
            &obs,
            &history,
            None,
            false,
        );
        assert!(default_user.contains("prompt_11"));
        assert!(!default_user.contains("prompt_8"));
        assert!(default_user.contains("out_19"));
        assert!(!default_user.contains("out_14"));

        let (_, expanded_user) = build_prompt_parts_with_limits(
            "[REPO_STATE]",
            "do thing",
            &obs,
            &history,
            None,
            false,
            10,
            16,
        );
        assert!(expanded_user.contains("prompt_2"));
        assert!(!expanded_user.contains("prompt_1\n"));
        assert!(expanded_user.contains("out_4"));
        assert!(!expanded_user.contains("out_3\n"));
    }
}
