//! # Interactive Split Commit Terminal Formatter & UI
//!
//! Visualizes proposed atomic commit clusters and provides an interactive
//! approval prompt before progressive staging and committing.

use std::io::{self, Write};
use std::path::Path;

use anyhow::Result;
use colored::Colorize;
use tsugi_core::types::SplitCommitPlan;
use tsugi_core::{TerminalObserver, TsugiEngine};

/// Pretty-print the proposed split commit plan to the terminal.
pub fn print_split_plan(plan: &SplitCommitPlan) {
    println!("\n  {}", "Proposed Commit Split Plan".white().bold());
    println!("  {}", "──────────────────────────".dimmed());
    println!("  {} {}\n", "Summary:".cyan(), plan.summary);

    let total = plan.commits.len();
    for (idx, commit) in plan.commits.iter().enumerate() {
        let tag = format!("[Commit {}/{}]", idx + 1, total);
        println!("  {} {}", tag.cyan().bold(), commit.message.white().bold());
        println!("     {} {}", "Rationale:".dimmed(), commit.explanation.dimmed());
        println!("     {} {} file(s):", "Files:".dimmed(), commit.files.len());
        for f in &commit.files {
            println!("       · {}", f.green());
        }
        println!();
    }

    if !plan.unassigned_files.is_empty() {
        println!(
            "  {} {}",
            "⚠".yellow().bold(),
            "The following files will remain uncommitted:".yellow()
        );
        for f in &plan.unassigned_files {
            println!("     · {}", f.yellow());
        }
        println!();
    }
}

/// Prompt the user to confirm execution of the split plan.
pub fn prompt_split_confirmation() -> io::Result<bool> {
    print!(
        "  {} ",
        "Proceed with progressive commits? [y/N]:".yellow().bold()
    );
    io::stdout().flush().ok();

    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    Ok(matches!(input.trim().to_lowercase().as_str(), "y" | "yes"))
}

/// Plan, preview, confirm, and progressively execute an atomic commit split.
pub fn run_split_workflow(
    engine: &TsugiEngine,
    repo_path: &Path,
    dry_run: bool,
    auto_confirm: bool,
    json_output: bool,
) -> Result<Option<Vec<String>>> {
    let plan = crate::spinner::with_spinner(!json_output, "Clustering changes with AI...", || {
        engine.plan_split(repo_path)
    })?;

    if json_output {
        println!("{}", serde_json::to_string_pretty(&plan)?);
        return Ok(None);
    }

    print_split_plan(&plan);

    if dry_run {
        println!("  {} Dry run mode enabled. No commits were created.", "ℹ".cyan());
        return Ok(None);
    }

    if !auto_confirm {
        let confirmed = prompt_split_confirmation()?;
        if !confirmed {
            println!("  {} Commit split cancelled. Working tree untouched.", "✖".red());
            return Ok(None);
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

    Ok(Some(executed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tsugi_core::types::ProposedCommit;

    #[test]
    fn test_print_split_plan_smoke() {
        let plan = SplitCommitPlan {
            summary: "Test split".to_string(),
            commits: vec![ProposedCommit {
                commit_type: "feat".to_string(),
                scope: Some("core".to_string()),
                message: "feat(core): test".to_string(),
                explanation: "test explanation".to_string(),
                files: vec!["file1.rs".to_string()],
            }],
            unassigned_files: vec!["file2.log".to_string()],
        };

        // Smoke test ensuring formatter runs without panic
        print_split_plan(&plan);
    }
}
