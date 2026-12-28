//! # Interactive Conflict Resolution UI
//!
//! Presents a 3-option quick-choice menu when merge or rebase conflicts are detected:
//! - [1] Keep Ours (HEAD)
//! - [2] Keep Theirs (Incoming branch)
//! - [3] Let tsugi AI synthesize resolution

use std::io::{self, Write};
use std::path::Path;

use anyhow::{Context, Result};
use colored::Colorize;

use tsugi_core::backend_client::select_inference_route;
use tsugi_core::merge_resolver::{
    self, BatchMergeResult, BatchSynthesisPlan, LockfileOutcome, VerificationSource,
    VerificationTarget,
};
use tsugi_core::types::{
    ConflictEntry, ConflictType, EscalationTaskKind, InferenceRoute, RepoState,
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

    let checkout_out = tsugi_core::executor::run_git_args(
        repo_path,
        &["checkout", side_flag, "--", file_path],
        60,
    )
    .with_context(|| format!("Failed to run git checkout {side_flag}"))?;

    if !checkout_out.success {
        anyhow::bail!("git checkout {side_flag} failed: {}", checkout_out.stderr);
    }

    let add_out = tsugi_core::executor::run_git_args(repo_path, &["add", file_path], 60)
        .context("Failed to run git add")?;

    if !add_out.success {
        anyhow::bail!("git add failed: {}", add_out.stderr);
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
    let args: &[&str] = if accept_deletion {
        &["rm", "--", file_path]
    } else {
        &["add", "--", file_path]
    };
    let out = tsugi_core::executor::run_git_args(repo_path, args, 60)
        .with_context(|| format!("Failed to run git {}", args[0]))?;
    if !out.success {
        anyhow::bail!("git {} failed for {}: {}", args[0], file_path, out.stderr);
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
#[allow(dead_code)]
#[deprecated(note = "Use `resolve_all_conflicts_with_ai` batch transaction workflow instead")]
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

fn is_tree_only_conflict(conflict: &ConflictEntry) -> bool {
    matches!(
        conflict.conflict_type,
        ConflictType::DeletedByUs | ConflictType::DeletedByThem
    ) && conflict.primary_hunk.is_none()
}

/// Format the active inference route for CLI status output.
pub fn format_routing_mode_label(route: &InferenceRoute) -> String {
    match route {
        InferenceRoute::Local1_5B => "Local 1.5B (offline GGUF)".to_string(),
        InferenceRoute::Escalated(ep) => {
            format!("Escalated ({} via {:?} at {})", ep.model, ep.protocol, ep.base_url)
        }
    }
}

fn format_verification_source_label(source: &VerificationSource) -> &'static str {
    match source {
        VerificationSource::ExplicitConfig => "explicit conflict_verify_cmd",
        VerificationSource::CargoToml => "auto-detected from Cargo.toml",
        VerificationSource::PackageJson => "auto-detected from package.json",
        VerificationSource::PyprojectToml => "auto-detected from pyproject.toml",
        VerificationSource::GoMod => "auto-detected from go.mod",
    }
}

#[cfg(test)]
fn format_targeted_verification_lines(targets: &[VerificationTarget]) -> Vec<String> {
    if targets.is_empty() {
        return vec!["Verification: none configured or detected".to_string()];
    }
    if targets.len() == 1 {
        let t = &targets[0];
        let src = format_verification_source_label(&t.source);
        return vec![match t.package_label {
            Some(ref label) => format!("Verification ({src}, target: {label}): {}", t.command),
            None => format!("Verification ({src}): {}", t.command),
        }];
    }
    let mut lines = vec![format!("Verification ({} targets):", targets.len())];
    for t in targets {
        lines.push(format!(
            "{} ({})",
            merge_resolver::format_verification_target_label(t),
            format_verification_source_label(&t.source)
        ));
    }
    lines
}

fn print_targeted_verifications(targets: &[VerificationTarget]) {
    if targets.is_empty() {
        println!(
            "  {} Verification: {}",
            "🧪".dimmed(),
            "none configured or detected".dimmed()
        );
        return;
    }
    if targets.len() == 1 {
        let t = &targets[0];
        let src = format_verification_source_label(&t.source);
        match t.package_label {
            Some(ref label) => println!(
                "  {} Verification ({}, target: {}): {}",
                "🧪".cyan(),
                src.dimmed(),
                label.cyan(),
                t.command.white().bold()
            ),
            None => println!(
                "  {} Verification ({}): {}",
                "🧪".cyan(),
                src.dimmed(),
                t.command.white().bold()
            ),
        }
        return;
    }
    println!(
        "  {} Verification ({} targets):",
        "🧪".cyan(),
        targets.len()
    );
    for t in targets {
        println!(
            "    {} {} ({})",
            "·".dimmed(),
            merge_resolver::format_verification_target_label(t)
                .white()
                .bold(),
            format_verification_source_label(&t.source).dimmed()
        );
    }
}

fn format_lockfile_advisory_for_path(path: &str, verify_command: Option<&str>) -> String {
    tsugi_core::conflict_facts::lockfile_advisory(path, verify_command)
}

/// Build user-facing advisory notes for generated lockfiles handled during batch merge.
pub fn format_lockfile_advisories(
    lockfiles_handled: &[String],
    verify_command: Option<&str>,
) -> Vec<String> {
    lockfiles_handled
        .iter()
        .map(|path| format_lockfile_advisory_for_path(path, verify_command))
        .collect()
}

/// Build user-facing advisory notes distinguishing regenerated lockfiles from fallback marker-cleared ones.
pub fn format_lockfile_advisories_with_outcomes(
    outcomes: &[LockfileOutcome],
    lockfiles_handled: &[String],
    verify_command: Option<&str>,
) -> Vec<String> {
    if outcomes.is_empty() {
        return format_lockfile_advisories(lockfiles_handled, verify_command);
    }

    let mut notes = Vec::with_capacity(outcomes.len().max(lockfiles_handled.len()));
    let mut covered = std::collections::HashSet::new();

    for outcome in outcomes {
        covered.insert(outcome.path.as_str());
        if outcome.regenerated {
            if let Some(ref cmd) = outcome.command {
                notes.push(format!("{}: regenerated via {cmd}", outcome.path));
            } else {
                notes.push(format!("{}: {}", outcome.path, outcome.note));
            }
        } else if let Some(ref cmd) = outcome.command {
            let detail = outcome
                .note
                .strip_prefix("markers cleared (--ours); ")
                .unwrap_or(&outcome.note);
            notes.push(format!(
                "{}: markers cleared (--ours); run {cmd} if dependencies changed ({detail})",
                outcome.path
            ));
        } else if outcome.note.contains("git rm") {
            notes.push(format!("{}: {}", outcome.path, outcome.note));
        } else {
            notes.push(format_lockfile_advisory_for_path(&outcome.path, verify_command));
        }
    }

    for path in lockfiles_handled {
        if !covered.contains(path.as_str()) {
            notes.push(format_lockfile_advisory_for_path(path, verify_command));
        }
    }

    notes
}

fn print_batch_synthesis_previews(repo_path: &Path, plan: &BatchSynthesisPlan) {
    println!(
        "\n  {} Batch Preview ({} synthesized file(s), {} generated lockfile(s)):",
        "📋".cyan(),
        plan.syntheses.len(),
        plan.lockfiles.len()
    );
    if !plan.deterministic_files.is_empty() {
        println!(
            "  {} Deterministic (whitespace/import-order, no LLM) ({}): {}",
            "⚡".green(),
            plan.deterministic_files.len(),
            plan.deterministic_files.join(", ").white()
        );
    }

    for synthesis in &plan.syntheses {
        println!(
            "\n  {} {}",
            "▶".cyan().bold(),
            synthesis.file_path.white().bold()
        );
        println!("    {} Rationale: {}", "·".dimmed(), synthesis.rationale.cyan());
        println!(
            "    {} Confidence: {:.0}% (0 conflict markers verified)",
            "·".dimmed(),
            synthesis.confidence * 100.0
        );

        let working_text =
            std::fs::read_to_string(repo_path.join(&synthesis.file_path)).unwrap_or_default();
        let preview =
            merge_resolver::format_conflict_diff_preview(&working_text, &synthesis.resolved_content);
        if !preview.is_empty() {
            println!("    {}", "┌── Synthesized Diff Preview ──────────────────".dimmed());
            for line in preview {
                if line.starts_with('-') {
                    println!("    {} {}", "│".dimmed(), line.red());
                } else {
                    println!("    {} {}", "│".dimmed(), line.green());
                }
            }
            println!("    {}", "└──".dimmed());
        }
    }

    if !plan.lockfiles.is_empty() {
        println!("\n  {} Generated lockfiles to handle:", "🔒".cyan());
        for lf in &plan.lockfiles {
            println!(
                "    {} {} (clear markers with --ours/--theirs before verification)",
                "·".dimmed(),
                lf.path.white()
            );
        }
    }
}

enum BatchResultLine {
    Synthesized(usize, String),
    Deterministic(usize, String),
    VerifyPassed(String),
    VerifyNone,
    RepairIterations(usize),
    RepairNonConflicted(String),
    RepairFiles(String),
    LockfilesHeader(usize, String),
    LockfileAdvisory(String),
}

#[cfg(test)]
impl BatchResultLine {
    fn to_plain_text(&self) -> String {
        match self {
            Self::Synthesized(n, files) => format!("Synthesized & staged ({n}): {files}"),
            Self::Deterministic(n, files) => {
                format!("Deterministic (whitespace/import-order, no LLM) ({n}): {files}")
            }
            Self::VerifyPassed(cmd) => format!("Verification passed: {cmd}"),
            Self::VerifyNone => "Verification: none configured or detected".to_string(),
            Self::RepairIterations(iters) => format!("Repair iterations used: {iters}"),
            Self::RepairNonConflicted(files) => {
                format!("Non-conflicted repair files modified: {files}")
            }
            Self::RepairFiles(files) => format!("Repair files modified: {files}"),
            Self::LockfilesHeader(n, files) => format!("Lockfiles handled ({n}): {files}"),
            Self::LockfileAdvisory(note) => note.clone(),
        }
    }
}

fn build_batch_merge_display_lines(result: &BatchMergeResult) -> Vec<BatchResultLine> {
    let mut lines = Vec::new();
    if !result.resolved_files.is_empty() {
        lines.push(BatchResultLine::Synthesized(
            result.resolved_files.len(),
            result.resolved_files.join(", "),
        ));
    }
    if !result.deterministic_files.is_empty() {
        lines.push(BatchResultLine::Deterministic(
            result.deterministic_files.len(),
            result.deterministic_files.join(", "),
        ));
    }
    if let Some(ref vcmd) = result.verify_command {
        lines.push(BatchResultLine::VerifyPassed(vcmd.clone()));
    } else {
        lines.push(BatchResultLine::VerifyNone);
    }
    if result.repair_iterations_used > 0 || !result.repair_files.is_empty() {
        let non_conflicted_repairs: Vec<&str> = result
            .repair_files
            .iter()
            .filter(|f| !result.resolved_files.contains(f))
            .map(String::as_str)
            .collect();
        lines.push(BatchResultLine::RepairIterations(
            result.repair_iterations_used,
        ));
        if !non_conflicted_repairs.is_empty() {
            lines.push(BatchResultLine::RepairNonConflicted(
                non_conflicted_repairs.join(", "),
            ));
        } else if !result.repair_files.is_empty() {
            lines.push(BatchResultLine::RepairFiles(
                result.repair_files.join(", "),
            ));
        }
    }
    if !result.lockfiles_handled.is_empty() {
        lines.push(BatchResultLine::LockfilesHeader(
            result.lockfiles_handled.len(),
            result.lockfiles_handled.join(", "),
        ));
        for note in format_lockfile_advisories_with_outcomes(
            &result.lockfile_outcomes,
            &result.lockfiles_handled,
            result.verify_command.as_deref(),
        ) {
            lines.push(BatchResultLine::LockfileAdvisory(note));
        }
    }
    lines
}

#[cfg(test)]
fn format_batch_merge_summary(result: &BatchMergeResult) -> Vec<String> {
    build_batch_merge_display_lines(result)
        .into_iter()
        .map(|l| l.to_plain_text())
        .collect()
}

fn print_batch_merge_result(result: &BatchMergeResult) {
    println!(
        "\n  {} Batch conflict resolution & verification succeeded!",
        "✔".green().bold()
    );
    for line in build_batch_merge_display_lines(result) {
        match line {
            BatchResultLine::Synthesized(n, files) => println!(
                "    {} Synthesized & staged ({}): {}",
                "·".dimmed(),
                n,
                files.white()
            ),
            BatchResultLine::Deterministic(n, files) => println!(
                "    {} Deterministic (whitespace/import-order, no LLM) ({}): {}",
                "⚡".green(),
                n,
                files.white()
            ),
            BatchResultLine::VerifyPassed(cmd) => {
                println!("    {} Verification passed: {}", "·".dimmed(), cmd.cyan())
            }
            BatchResultLine::VerifyNone => println!(
                "    {} Verification: {}",
                "·".dimmed(),
                "none configured or detected".dimmed()
            ),
            BatchResultLine::RepairIterations(iters) => println!(
                "    {} Repair iterations used: {}",
                "·".dimmed(),
                iters.to_string().cyan()
            ),
            BatchResultLine::RepairNonConflicted(files) => println!(
                "    {} Non-conflicted repair files modified: {}",
                "·".dimmed(),
                files.yellow()
            ),
            BatchResultLine::RepairFiles(files) => println!(
                "    {} Repair files modified: {}",
                "·".dimmed(),
                files.yellow()
            ),
            BatchResultLine::LockfilesHeader(n, files) => println!(
                "    {} Lockfiles handled ({}): {}",
                "·".dimmed(),
                n,
                files.white()
            ),
            BatchResultLine::LockfileAdvisory(note) => {
                println!("    {} {}", "ℹ".cyan(), note.dimmed())
            }
        }
    }
}

/// Resolve all active conflicts in `state` using the two-phase batch workflow under a single
/// outer `SafetyVault` checkpoint managed inside `tsugi_core::merge_resolver`.
/// Returns the number of conflicted files resolved and staged.
pub fn resolve_all_conflicts_with_ai(
    engine: &TsugiEngine,
    repo_path: &Path,
    state: &RepoState,
    target_files: Option<&[String]>,
    auto_confirm: bool,
) -> Result<usize> {
    resolve_all_conflicts_with_ai_inner(
        engine,
        repo_path,
        state,
        target_files,
        auto_confirm,
        |synth_count, lockfile_count| {
            print!(
                "\n  {} ",
                format!(
                    "Apply batch merge ({} file(s), {} lockfile(s)) and run verification? [y/N]:",
                    synth_count, lockfile_count
                )
                .yellow()
                .bold()
            );
            io::stdout().flush().ok();
            let mut ans = String::new();
            io::stdin().read_line(&mut ans)?;
            Ok(matches!(ans.trim().to_lowercase().as_str(), "y" | "yes"))
        },
    )
}

fn resolve_all_conflicts_with_ai_inner<F>(
    engine: &TsugiEngine,
    repo_path: &Path,
    state: &RepoState,
    target_files: Option<&[String]>,
    auto_confirm: bool,
    mut confirm_batch: F,
) -> Result<usize>
where
    F: FnMut(usize, usize) -> Result<bool>,
{
    let selected_conflicts: Vec<ConflictEntry> = state
        .conflicts
        .iter()
        .filter(|c| match target_files {
            Some(targets) if !targets.is_empty() => targets.iter().any(|t| t == &c.path),
            _ => true,
        })
        .cloned()
        .collect();

    if selected_conflicts.is_empty() {
        return Ok(0);
    }

    let task_kind = if selected_conflicts.len() > 1 {
        EscalationTaskKind::MultiFileMerge
    } else {
        EscalationTaskKind::SemanticConflict
    };
    let route = select_inference_route(task_kind, state, engine.config());
    println!(
        "\n  {} Active routing mode: {}",
        "🔀".cyan(),
        format_routing_mode_label(&route).cyan().bold()
    );

    let affected_paths: Vec<String> = selected_conflicts.iter().map(|c| c.path.clone()).collect();
    let verify_targets =
        merge_resolver::detect_targeted_verifications(repo_path, &affected_paths, engine.config());
    print_targeted_verifications(&verify_targets);

    let mut tree_conflicts = Vec::new();
    let mut batch_targets = Vec::new();
    for conflict in selected_conflicts {
        if is_tree_only_conflict(&conflict) {
            tree_conflicts.push(conflict);
        } else {
            batch_targets.push(conflict);
        }
    }

    if auto_confirm && !tree_conflicts.is_empty() {
        println!(
            "  {} Skipping {} interactive tree conflict(s) in `--yes` mode.",
            "ℹ".cyan(),
            tree_conflicts.len()
        );
    }

    if !batch_targets.is_empty() {
        println!(
            "\n  {} Synthesizing batch 3-way resolution for {} file(s)...",
            "🧠".cyan(),
            batch_targets.len()
        );
    }

    let outcome = engine.resolve_conflicts_batch(
        repo_path,
        state,
        &tree_conflicts,
        &batch_targets,
        auto_confirm,
        |trees| {
            let mut resolved = 0usize;
            for conflict in trees {
                if resolve_interactive_choice(repo_path, conflict)? {
                    resolved += 1;
                }
            }
            Ok::<usize, anyhow::Error>(resolved)
        },
        |targets, synth_err| {
            println!(
                "  {} AI batch merge synthesis unavailable: {}",
                "⚠".yellow(),
                synth_err
            );
            let mut resolved = 0usize;
            for conflict in targets {
                if resolve_interactive_choice(repo_path, conflict)? {
                    resolved += 1;
                }
            }
            Ok::<usize, anyhow::Error>(resolved)
        },
        |batch_plan| {
            print_batch_synthesis_previews(repo_path, batch_plan);
            confirm_batch(batch_plan.syntheses.len(), batch_plan.lockfiles.len())
        },
    );

    match outcome {
        Ok(merge_resolver::BatchTransactionOutcome::Applied {
            tree_resolved,
            result,
        }) => {
            print_batch_merge_result(&result);
            Ok(tree_resolved + result.resolved_files.len() + result.lockfiles_handled.len())
        }
        Ok(merge_resolver::BatchTransactionOutcome::ResolvedWithoutBatch { resolved_count }) => {
            Ok(resolved_count)
        }
        Ok(merge_resolver::BatchTransactionOutcome::Declined { restored_snapshot }) => {
            if restored_snapshot {
                println!(
                    "  {} Batch merge declined; SafetyVault restored pre-resolution conflict state.",
                    "↩".yellow()
                );
            } else {
                println!(
                    "  {} Batch merge declined; working tree left untouched.",
                    "·".dimmed()
                );
            }
            Ok(0)
        }
        Err(e) => {
            println!(
                "\n  {} Verification/repair failed; SafetyVault atomically rolled back all changes.",
                "↩".red().bold()
            );
            Err(e)
        }
    }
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

    #[test]
    fn test_format_routing_mode_label_and_lockfile_advisories() {
        let local = format_routing_mode_label(&InferenceRoute::Local1_5B);
        assert!(local.contains("Local 1.5B"));

        let escalated = format_routing_mode_label(&InferenceRoute::Escalated(
            tsugi_core::types::EscalatedEndpoint {
                base_url: "http://127.0.0.1:11434/v1".to_string(),
                model: "qwen2.5-coder:14b".to_string(),
                protocol: tsugi_core::types::BackendProtocol::OpenAiCompatible,
                api_key_env: None,
                inline_api_key: None,
                context_tokens: 32768,
                generation_tokens: 4096,
                max_agent_steps: 12,
                source_is_merge_config: true,
            },
        ));
        assert!(escalated.contains("Escalated"));
        assert!(escalated.contains("qwen2.5-coder:14b"));
        assert!(escalated.contains("http://127.0.0.1:11434/v1"));

        let advisories = format_lockfile_advisories(
            &[
                "Cargo.lock".to_string(),
                "pnpm-lock.yaml".to_string(),
                "poetry.lock".to_string(),
            ],
            Some("cargo check --all-targets"),
        );
        assert_eq!(advisories.len(), 3);
        assert!(advisories[0].contains("Cargo.lock") && advisories[0].contains("cargo verification"));
        assert!(advisories[1].contains("pnpm install --lockfile-only --ignore-scripts"));
        assert!(advisories[2].contains("poetry lock"));
    }

    #[test]
    fn test_format_lockfile_outcomes_and_batch_merge_summary() {
        let outcomes = vec![
            LockfileOutcome {
                path: "Cargo.lock".to_string(),
                regenerated: true,
                command: Some("cargo generate-lockfile".to_string()),
                note: "regenerated via `cargo generate-lockfile`".to_string(),
            },
            LockfileOutcome {
                path: "package-lock.json".to_string(),
                regenerated: false,
                command: Some("npm install --package-lock-only --ignore-scripts".to_string()),
                note: "markers cleared (--ours); `npm install --package-lock-only --ignore-scripts` fallback (tool 'npm' not found)".to_string(),
            },
        ];

        let advisories = format_lockfile_advisories_with_outcomes(
            &outcomes,
            &["Cargo.lock".to_string(), "package-lock.json".to_string()],
            Some("cargo check --all-targets"),
        );
        assert_eq!(advisories.len(), 2);
        assert!(advisories[0].contains("Cargo.lock: regenerated via cargo generate-lockfile"));
        assert!(advisories[1].contains(
            "package-lock.json: markers cleared (--ours); run npm install --package-lock-only --ignore-scripts"
        ));
        assert!(advisories[1].contains("tool 'npm' not found"));

        let result = BatchMergeResult {
            resolved_files: vec!["src/imports.rs".to_string(), "src/logic.rs".to_string()],
            repair_files: Vec::new(),
            lockfiles_handled: vec!["Cargo.lock".to_string(), "package-lock.json".to_string()],
            lockfile_outcomes: outcomes,
            deterministic_files: vec!["src/imports.rs".to_string()],
            verify_command: Some("cargo check --all-targets".to_string()),
            repair_iterations_used: 0,
            rolled_back: false,
        };
        let summary = format_batch_merge_summary(&result);
        assert!(
            summary
                .iter()
                .any(|l| l.contains("Deterministic (whitespace/import-order, no LLM) (1): src/imports.rs"))
        );
        assert!(summary.iter().any(|l| l.contains("regenerated via cargo generate-lockfile")));
        assert!(
            summary
                .iter()
                .any(|l| l.contains("markers cleared (--ours); run npm install"))
        );

        let targets = vec![
            VerificationTarget {
                command: "npm run typecheck".to_string(),
                working_dir: std::path::PathBuf::from("apps/web"),
                source: VerificationSource::PackageJson,
                package_label: Some("apps/web".to_string()),
            },
            VerificationTarget {
                command: "pytest".to_string(),
                working_dir: std::path::PathBuf::from("services/api"),
                source: VerificationSource::PyprojectToml,
                package_label: Some("services/api".to_string()),
            },
        ];
        let lines = format_targeted_verification_lines(&targets);
        assert_eq!(lines[0], "Verification (2 targets):");
        assert!(lines[1].contains("[apps/web] npm run typecheck"));
        assert!(lines[2].contains("[services/api] pytest"));
    }
}
