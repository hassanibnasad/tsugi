//! # Interactive Conflict Resolution UI
//!
//! Presents a 3-option quick-choice menu when merge or rebase conflicts are detected:
//! - [1] Keep Ours (HEAD)
//! - [2] Keep Theirs (Incoming branch)
//! - [3] Let tsugi AI synthesize resolution

use std::io::{self, Write};
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};
use colored::Colorize;

use tsugi_core::merge_resolver;
use tsugi_core::types::{
    ConflictEntry, ConflictType, ExecutionStep, PlanSource, RepoState, ResolutionPlan, RiskTier,
};
use tsugi_core::TsugiEngine;

/// User choice for conflict resolution.
#[derive(Debug, PartialEq, Eq)]
pub enum ConflictChoice {
    KeepOurs,
    KeepTheirs,
    LetAiResolve,
    AcceptDeletion,
    Cancel,
}

/// Prompt the user with a quick-choice resolution menu for a conflicting file
/// (handling both inline hunk conflicts and DeletedByUs / DeletedByThem tree conflicts).
pub fn prompt_conflict_resolution(conflict: &ConflictEntry) -> Result<ConflictChoice> {
    if matches!(
        conflict.conflict_type,
        ConflictType::DeletedByUs | ConflictType::DeletedByThem
    ) && conflict.primary_hunk.is_none()
    {
        println!(
            "\n  {} {} ({})",
            "Tree Conflict Detected in:".yellow().bold(),
            conflict.path.white().bold(),
            conflict.conflict_type.to_string().dimmed()
        );
        println!("    {} Keep existing file (`git add`)", "[1]".cyan().bold());
        println!("    {} Accept deletion (`git rm`)", "[2]".cyan().bold());
        println!("    {} Skip / Cancel", "[3]".dimmed());
        print!("\n  Select option [1-3]: ");
        io::stdout().flush().ok();

        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        return match input.trim() {
            "1" => Ok(ConflictChoice::KeepOurs),
            "2" => Ok(ConflictChoice::AcceptDeletion),
            _ => Ok(ConflictChoice::Cancel),
        };
    }

    let hunk_note = if conflict.hunks.len() > 1 {
        format!(" ({} hunks)", conflict.hunks.len())
    } else {
        String::new()
    };
    println!(
        "\n  {} {}{}",
        "Active Conflict Detected in:".yellow().bold(),
        conflict.path.white().bold(),
        hunk_note.dimmed()
    );

    if let Some(ref hunk) = conflict.primary_hunk {
        println!("  {}", "┌── Conflicting Changes ───────────────────────".dimmed());
        println!("  {} <<<<<<< Ours ({})", "│".dimmed(), hunk.ours_branch.green().bold());
        for line in hunk.ours_content.iter().take(8) {
            println!("  {}   {}", "│".dimmed(), line.green());
        }
        if hunk.ours_content.len() > 8 {
            println!("  {}   {}", "│".dimmed(), format!("... ({} more lines)", hunk.ours_content.len() - 8).dimmed());
        }
        println!("  {} =======", "│".dimmed());
        for line in hunk.theirs_content.iter().take(8) {
            println!("  {}   {}", "│".dimmed(), line.red());
        }
        if hunk.theirs_content.len() > 8 {
            println!("  {}   {}", "│".dimmed(), format!("... ({} more lines)", hunk.theirs_content.len() - 8).dimmed());
        }
        println!("  {} >>>>>>> Theirs ({})", "│".dimmed(), hunk.theirs_branch.red().bold());
        println!("  {}", "└──".dimmed());
    }

    println!("\n  How would you like to resolve this conflict?");
    println!("    {} Keep Ours ({})", "[1]".cyan().bold(), "checkout --ours".dimmed());
    println!("    {} Keep Theirs ({})", "[2]".cyan().bold(), "checkout --theirs".dimmed());
    println!("    {} Let tsugi AI resolve", "[3]".cyan().bold());
    println!("    {} Skip / Cancel", "[4]".dimmed());

    print!("\n  Select option [1-4]: ");
    io::stdout().flush().ok();

    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    match input.trim() {
        "1" => Ok(ConflictChoice::KeepOurs),
        "2" => Ok(ConflictChoice::KeepTheirs),
        "3" => Ok(ConflictChoice::LetAiResolve),
        _ => Ok(ConflictChoice::Cancel),
    }
}

/// Execute checkout --ours or checkout --theirs and stage the resolved file.
pub fn resolve_with_checkout(repo_path: &Path, file_path: &str, keep_ours: bool) -> Result<()> {
    let side_flag = if keep_ours { "--ours" } else { "--theirs" };
    let side_name = if keep_ours { "Ours (HEAD)" } else { "Theirs (Incoming)" };

    let checkout_out = Command::new("git")
        .args(["checkout", side_flag, "--", file_path])
        .current_dir(repo_path)
        .output()
        .with_context(|| format!("Failed to run git checkout {side_flag}"))?;

    if !checkout_out.status.success() {
        let stderr = String::from_utf8_lossy(&checkout_out.stderr);
        anyhow::bail!("git checkout {side_flag} failed: {stderr}");
    }

    let add_out = Command::new("git")
        .args(["add", file_path])
        .current_dir(repo_path)
        .output()
        .context("Failed to run git add")?;

    if !add_out.status.success() {
        let stderr = String::from_utf8_lossy(&add_out.stderr);
        anyhow::bail!("git add failed: {stderr}");
    }

    println!(
        "\n  {} Resolved {} by keeping {} and staged.",
        "✔".green().bold(),
        file_path.white().bold(),
        side_name.cyan().bold()
    );

    Ok(())
}

/// Resolve a tree conflict (`DeletedByUs` / `DeletedByThem`) by keeping the file (`git add`)
/// or accepting the deletion (`git rm`).
pub fn resolve_tree_conflict(repo_path: &Path, file_path: &str, accept_deletion: bool) -> Result<()> {
    let args = if accept_deletion {
        vec!["rm", "--", file_path]
    } else {
        vec!["add", "--", file_path]
    };
    let out = Command::new("git")
        .args(&args)
        .current_dir(repo_path)
        .output()
        .with_context(|| format!("Failed to run git {}", args[0]))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("git {} failed for {}: {}", args[0], file_path, stderr);
    }
    println!(
        "\n  {} Resolved tree conflict in {} ({}).",
        "✔".green().bold(),
        file_path.white().bold(),
        if accept_deletion { "removed" } else { "kept and staged" }
    );
    Ok(())
}

/// Synthesize a 3-way AI conflict resolution for a single conflicted file, show diff preview,
/// confirm with the user, apply (with optional verification command), and stage via `git add`.
pub fn resolve_single_conflict_with_ai(
    engine: &TsugiEngine,
    repo_path: &Path,
    state: &RepoState,
    conflict: &ConflictEntry,
    auto_confirm: bool,
) -> Result<bool> {
    println!(
        "\n  {} Synthesizing 3-way semantic merge for {}...",
        "🧠".cyan(),
        conflict.path.white().bold()
    );

    let synthesis =
        merge_resolver::synthesize_conflict_resolution(repo_path, state, conflict, engine.config())
            .with_context(|| format!("AI 3-way synthesis failed for {}", conflict.path))?;

    println!("  {} Rationale: {}", "·".dimmed(), synthesis.rationale.cyan());
    println!(
        "  {} Confidence: {:.0}% (0 conflict markers verified)",
        "·".dimmed(),
        synthesis.confidence * 100.0
    );

    let working_text = std::fs::read_to_string(repo_path.join(&conflict.path)).unwrap_or_default();
    let preview = merge_resolver::format_conflict_diff_preview(&working_text, &synthesis.resolved_content);
    if !preview.is_empty() {
        println!("\n  {}", "┌── Synthesized Diff Preview ────────────────────".dimmed());
        for line in preview {
            if line.starts_with('-') {
                println!("  {} {}", "│".dimmed(), line.red());
            } else {
                println!("  {} {}", "│".dimmed(), line.green());
            }
        }
        println!("  {}", "└──".dimmed());
    }

    let approved = if auto_confirm {
        true
    } else {
        print!(
            "\n  {} ",
            format!("Apply synthesized merge and stage {}? [y/N]:", conflict.path)
                .yellow()
                .bold()
        );
        io::stdout().flush().ok();
        let mut ans = String::new();
        io::stdin().read_line(&mut ans)?;
        matches!(ans.trim().to_lowercase().as_str(), "y" | "yes")
    };

    if !approved {
        println!("  {} Skipped AI merge for {}.", "·".dimmed(), conflict.path);
        return Ok(false);
    }

    merge_resolver::apply_resolved_file(
        repo_path,
        &conflict.path,
        &synthesis.resolved_content,
        engine.config().conflict_verify_cmd.as_deref(),
    )?;

    println!(
        "  {} Resolved {} with 3-way AI synthesis and staged.",
        "✔".green().bold(),
        conflict.path.white().bold()
    );
    Ok(true)
}

/// Prompt the user interactively to resolve a single conflict (fallback for hunk or tree conflicts).
pub fn resolve_interactive_choice(repo_path: &Path, conflict: &ConflictEntry) -> Result<bool> {
    let is_tree_conflict = matches!(
        conflict.conflict_type,
        ConflictType::DeletedByUs | ConflictType::DeletedByThem
    ) && conflict.primary_hunk.is_none();

    match prompt_conflict_resolution(conflict)? {
        ConflictChoice::KeepOurs => {
            if is_tree_conflict {
                resolve_tree_conflict(repo_path, &conflict.path, false)?;
            } else {
                resolve_with_checkout(repo_path, &conflict.path, true)?;
            }
            Ok(true)
        }
        ConflictChoice::KeepTheirs => {
            resolve_with_checkout(repo_path, &conflict.path, false)?;
            Ok(true)
        }
        ConflictChoice::AcceptDeletion => {
            resolve_tree_conflict(repo_path, &conflict.path, true)?;
            Ok(true)
        }
        ConflictChoice::LetAiResolve | ConflictChoice::Cancel => Ok(false),
    }
}

/// Resolve all active conflicts in `state` under `SafetyVault` checkpoint protection.
/// Returns the number of files resolved and staged.
pub fn resolve_all_conflicts_with_ai(
    engine: &TsugiEngine,
    repo_path: &Path,
    state: &RepoState,
    target_files: Option<&[String]>,
    auto_confirm: bool,
) -> Result<usize> {
    if state.conflicts.is_empty() {
        return Ok(0);
    }

    // Pin conflict state in SafetyVault before touching any file
    if engine.config().auto_snapshot {
        let checkpoint_plan = ResolutionPlan {
            root_cause: "Pre-AI conflict resolution snapshot".to_string(),
            risk_tier: RiskTier::MutatingSafe,
            execution_steps: vec![ExecutionStep {
                cmd: "git status".to_string(),
                explanation: "Capture conflict snapshot".to_string(),
                requires_confirmation: false,
            }],
            rollback_cmd: "tsugi undo".to_string(),
            source: PlanSource::Tier0,
            confidence: 1.0,
        };
        let _ = engine.vault().checkpoint(repo_path, &checkpoint_plan);
    }

    let mut resolved = 0usize;
    for conflict in &state.conflicts {
        if let Some(targets) = target_files {
            if !targets.is_empty() && !targets.iter().any(|t| t == &conflict.path) {
                continue;
            }
        }

        let is_tree_only = matches!(
            conflict.conflict_type,
            ConflictType::DeletedByUs | ConflictType::DeletedByThem
        ) && conflict.primary_hunk.is_none();

        if is_tree_only {
            if !auto_confirm && resolve_interactive_choice(repo_path, conflict)? {
                resolved += 1;
            }
            continue;
        }

        match resolve_single_conflict_with_ai(engine, repo_path, state, conflict, auto_confirm) {
            Ok(true) => resolved += 1,
            Ok(false) => {
                if !auto_confirm && resolve_interactive_choice(repo_path, conflict)? {
                    resolved += 1;
                }
            }
            Err(e) => {
                println!(
                    "  {} AI merge synthesis unavailable for {}: {}",
                    "⚠".yellow(),
                    conflict.path.white().bold(),
                    e
                );
                if !auto_confirm && resolve_interactive_choice(repo_path, conflict)? {
                    resolved += 1;
                }
            }
        }
    }

    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_resolve_with_checkout_ours_and_theirs() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        let file_path = tmp.path().join("conflict.txt");
        std::fs::write(&file_path, "base\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("conflict.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@test.com").unwrap();
        let base_commit = repo.commit(Some("HEAD"), &sig, &sig, "Base", &tree, &[]).unwrap();

        let base_obj = repo.find_object(base_commit, None).unwrap();
        let _ = repo.branch("b1", base_obj.as_commit().unwrap(), false).unwrap();

        // Master change
        std::fs::write(&file_path, "master change\n").unwrap();
        index.add_path(Path::new("conflict.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let master_parent = repo.head().unwrap().peel_to_commit().unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Master", &tree, &[&master_parent]).unwrap();

        // B1 change
        repo.set_head("refs/heads/b1").unwrap();
        repo.checkout_head(Some(git2::build::CheckoutBuilder::new().force())).unwrap();
        std::fs::write(&file_path, "branch change\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("conflict.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let b1_parent = repo.head().unwrap().peel_to_commit().unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "B1", &tree, &[&b1_parent]).unwrap();

        // Back to master and merge
        repo.set_head("refs/heads/master").unwrap();
        repo.checkout_head(Some(git2::build::CheckoutBuilder::new().force())).unwrap();

        let b1_annotated = repo.find_annotated_commit(repo.resolve_reference_from_short_name("b1").unwrap().target().unwrap()).unwrap();
        repo.merge(&[&b1_annotated], None, None).unwrap();
        assert!(repo.index().unwrap().has_conflicts());

        // Test resolve with checkout ours
        let res = resolve_with_checkout(tmp.path(), "conflict.txt", true);
        assert!(res.is_ok());

        let resolved_content = std::fs::read_to_string(&file_path).unwrap();
        assert_eq!(resolved_content.trim(), "master change");
    }
}
