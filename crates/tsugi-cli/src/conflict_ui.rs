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

use tsugi_core::backend_client::select_inference_route;
use tsugi_core::merge_resolver::{
    self, BatchMergeResult, BatchSynthesisPlan, LockfileOutcome, VerificationSource,
};
use tsugi_core::types::{
    ConflictEntry, ConflictType, EscalationTaskKind, ExecutionStep, InferenceRoute, PlanSource,
    RepoState, ResolutionPlan, RiskTier,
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
#[allow(dead_code)]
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

fn format_lockfile_advisory_for_path(path: &str, verify_command: Option<&str>) -> String {
    let name = Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path);
    match name {
        "Cargo.lock" => {
            if verify_command.is_some_and(|c| c.contains("cargo")) {
                format!(
                    "{path}: conflict markers cleared (--ours) and refreshed against Cargo.toml during cargo verification"
                )
            } else {
                format!(
                    "{path}: conflict markers cleared (--ours); run `cargo check` if Cargo.toml dependencies changed"
                )
            }
        }
        "package-lock.json" => format!(
            "{path}: conflict markers cleared (--ours); run `npm install` if package.json dependencies changed"
        ),
        "pnpm-lock.yaml" => format!(
            "{path}: conflict markers cleared (--ours); run `pnpm install` if package.json dependencies changed"
        ),
        "yarn.lock" => format!(
            "{path}: conflict markers cleared (--ours); run `yarn install` if package.json dependencies changed"
        ),
        "bun.lock" | "bun.lockb" => format!(
            "{path}: conflict markers cleared (--ours); run `bun install` if package.json dependencies changed"
        ),
        "poetry.lock" => format!(
            "{path}: conflict markers cleared (--ours); run `poetry lock` if pyproject.toml dependencies changed"
        ),
        "go.sum" => format!(
            "{path}: conflict markers cleared (--ours); run `go mod tidy` if go.mod dependencies changed"
        ),
        "Gemfile.lock" => format!(
            "{path}: conflict markers cleared (--ours); run `bundle lock` if Gemfile dependencies changed"
        ),
        _ => format!(
            "{path}: generated lockfile markers cleared (--ours); regenerate via your package manager if needed"
        ),
    }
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

fn make_batch_checkpoint_plan() -> ResolutionPlan {
    ResolutionPlan {
        root_cause: "Pre-AI batch conflict resolution snapshot".to_string(),
        risk_tier: RiskTier::MutatingSafe,
        execution_steps: vec![ExecutionStep {
            cmd: "git status".to_string(),
            explanation: "Capture conflict snapshot".to_string(),
            requires_confirmation: false,
        }],
        rollback_cmd: "tsugi undo".to_string(),
        source: PlanSource::Tier0,
        confidence: 1.0,
    }
}

fn rollback_if_checkpointed(
    engine: &TsugiEngine,
    repo_path: &Path,
    snapshot: Option<&tsugi_core::types::SnapshotRecord>,
) -> Result<()> {
    if let Some(snap) = snapshot {
        engine
            .vault()
            .rollback_snapshot(repo_path, snap)
            .context("Failed to rollback pre-resolution SafetyVault snapshot")?;
    }
    Ok(())
}

/// Resolve all active conflicts in `state` using the two-phase batch workflow under a single
/// outer `SafetyVault` checkpoint (`synthesize_batch_conflicts` -> batch preview & confirmation
/// -> `apply_verify_and_repair_batch`).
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

    match merge_resolver::detect_repo_verification(repo_path, engine.config()) {
        Some(vplan) => {
            println!(
                "  {} Verification ({}): {}",
                "🧪".cyan(),
                format_verification_source_label(&vplan.source).dimmed(),
                vplan.command.white().bold()
            );
        }
        None => {
            println!(
                "  {} Verification: {}",
                "🧪".dimmed(),
                "none configured or detected".dimmed()
            );
        }
    }

    let mut tree_conflicts = Vec::new();
    let mut batch_targets = Vec::new();
    for conflict in selected_conflicts {
        if is_tree_only_conflict(&conflict) {
            tree_conflicts.push(conflict);
        } else {
            batch_targets.push(conflict);
        }
    }

    let checkpoint_plan = make_batch_checkpoint_plan();
    let mut snapshot: Option<tsugi_core::types::SnapshotRecord> = None;

    // Defer SafetyVault checkpoint until immediately before the first potential mutation.
    let mut tree_resolved = 0usize;
    if !auto_confirm && !tree_conflicts.is_empty() {
        snapshot = Some(
            engine
                .vault()
                .checkpoint(repo_path, &checkpoint_plan)
                .context("Failed to capture SafetyVault checkpoint before tree conflict resolution")?,
        );
        for conflict in &tree_conflicts {
            match resolve_interactive_choice(repo_path, conflict) {
                Ok(true) => tree_resolved += 1,
                Ok(false) => {}
                Err(e) => {
                    let _ = rollback_if_checkpointed(engine, repo_path, snapshot.as_ref());
                    return Err(e);
                }
            }
        }
    } else if !tree_conflicts.is_empty() {
        println!(
            "  {} Skipping {} interactive tree conflict(s) in `--yes` mode.",
            "ℹ".cyan(),
            tree_conflicts.len()
        );
    }

    if batch_targets.is_empty() {
        if tree_resolved == 0 {
            rollback_if_checkpointed(engine, repo_path, snapshot.as_ref())?;
        }
        return Ok(tree_resolved);
    }

    println!(
        "\n  {} Synthesizing batch 3-way resolution for {} file(s)...",
        "🧠".cyan(),
        batch_targets.len()
    );

    let batch_plan = match merge_resolver::synthesize_batch_conflicts(
        repo_path,
        state,
        &batch_targets,
        engine.config(),
    ) {
        Ok(plan) => plan,
        Err(e) => {
            println!(
                "  {} AI batch merge synthesis unavailable: {}",
                "⚠".yellow(),
                e
            );
            if auto_confirm {
                let _ = rollback_if_checkpointed(engine, repo_path, snapshot.as_ref());
                return Err(e.into());
            }
            if snapshot.is_none() {
                snapshot = Some(
                    engine
                        .vault()
                        .checkpoint(repo_path, &checkpoint_plan)
                        .context("Failed to capture SafetyVault checkpoint before interactive fallback")?,
                );
            }
            let mut fallback_resolved = 0usize;
            for conflict in &batch_targets {
                match resolve_interactive_choice(repo_path, conflict) {
                    Ok(true) => fallback_resolved += 1,
                    Ok(false) => {}
                    Err(err) => {
                        let _ = rollback_if_checkpointed(engine, repo_path, snapshot.as_ref());
                        return Err(err);
                    }
                }
            }
            let total_resolved = tree_resolved + fallback_resolved;
            if total_resolved == 0 {
                rollback_if_checkpointed(engine, repo_path, snapshot.as_ref())?;
            }
            return Ok(total_resolved);
        }
    };

    if batch_plan.syntheses.is_empty() && batch_plan.lockfiles.is_empty() {
        if tree_resolved == 0 {
            rollback_if_checkpointed(engine, repo_path, snapshot.as_ref())?;
        }
        return Ok(tree_resolved);
    }

    print_batch_synthesis_previews(repo_path, &batch_plan);

    if !auto_confirm {
        let approved = match confirm_batch(batch_plan.syntheses.len(), batch_plan.lockfiles.len()) {
            Ok(yes) => yes,
            Err(e) => {
                let _ = rollback_if_checkpointed(engine, repo_path, snapshot.as_ref());
                return Err(e);
            }
        };
        if !approved {
            if snapshot.is_some() {
                rollback_if_checkpointed(engine, repo_path, snapshot.as_ref())?;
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
            return Ok(0);
        }
    }

    // Create the single outer checkpoint now if no tree-conflict checkpoint was taken earlier.
    let active_snapshot = match snapshot {
        Some(s) => s,
        None => engine
            .vault()
            .checkpoint(repo_path, &checkpoint_plan)
            .context("Failed to capture SafetyVault checkpoint before batch apply")?,
    };

    match merge_resolver::apply_verify_and_repair_batch(
        repo_path,
        state,
        &batch_plan,
        engine.vault(),
        Some(&active_snapshot),
        engine.config(),
    ) {
        Ok(result) => {
            print_batch_merge_result(&result);
            Ok(tree_resolved + result.resolved_files.len() + result.lockfiles_handled.len())
        }
        Err(e) => {
            println!(
                "\n  {} Verification/repair failed; SafetyVault atomically rolled back all changes.",
                "↩".red().bold()
            );
            Err(e.into())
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
        assert!(advisories[1].contains("pnpm install"));
        assert!(advisories[2].contains("poetry lock"));
    }

    fn spawn_mock_openai_server(
        responses: Vec<serde_json::Value>,
    ) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://127.0.0.1:{}/v1", addr.port());

        let handle = std::thread::spawn(move || {
            for resp_json in responses {
                let (mut stream, _) = match listener.accept() {
                    Ok(s) => s,
                    Err(_) => break,
                };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if let Some(val) = lower.strip_prefix("content-length:") {
                        content_length = val.trim().parse().unwrap_or(0);
                    }
                    if line == "\r\n" || line == "\n" {
                        break;
                    }
                }
                if content_length > 0 {
                    let mut body = vec![0u8; content_length];
                    let _ = reader.read_exact(&mut body);
                }
                let body_str = resp_json.to_string();
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_str.len(),
                    body_str
                );
                let _ = stream.write_all(http_resp.as_bytes());
                let _ = stream.flush();
            }
        });

        (base_url, handle)
    }

    fn setup_two_file_merge_conflict(repo_dir: &Path) {
        let repo = git2::Repository::init(repo_dir).unwrap();
        let a_path = repo_dir.join("a.txt");
        let b_path = repo_dir.join("b.txt");
        std::fs::write(&a_path, "base a\n").unwrap();
        std::fs::write(&b_path, "base b\n").unwrap();

        let mut index = repo.index().unwrap();
        index.add_path(Path::new("a.txt")).unwrap();
        index.add_path(Path::new("b.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@test.com").unwrap();
        let base_commit = repo
            .commit(Some("HEAD"), &sig, &sig, "Base", &tree, &[])
            .unwrap();
        let base_obj = repo.find_object(base_commit, None).unwrap();
        repo.branch("feature", base_obj.as_commit().unwrap(), false)
            .unwrap();

        // Master edits both files
        std::fs::write(&a_path, "ours a\n").unwrap();
        std::fs::write(&b_path, "ours b\n").unwrap();
        index.add_path(Path::new("a.txt")).unwrap();
        index.add_path(Path::new("b.txt")).unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let master_parent = repo.head().unwrap().peel_to_commit().unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Master", &tree, &[&master_parent])
            .unwrap();

        // Feature edits both files
        repo.set_head("refs/heads/feature").unwrap();
        repo.checkout_head(Some(git2::build::CheckoutBuilder::new().force()))
            .unwrap();
        std::fs::write(&a_path, "theirs a\n").unwrap();
        std::fs::write(&b_path, "theirs b\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("a.txt")).unwrap();
        index.add_path(Path::new("b.txt")).unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let feat_parent = repo.head().unwrap().peel_to_commit().unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Feature", &tree, &[&feat_parent])
            .unwrap();

        // Merge feature into master -> 2 conflicted files
        repo.set_head("refs/heads/master").unwrap();
        repo.checkout_head(Some(git2::build::CheckoutBuilder::new().force()))
            .unwrap();
        let feat_annotated = repo
            .find_annotated_commit(
                repo.resolve_reference_from_short_name("feature")
                    .unwrap()
                    .target()
                    .unwrap(),
            )
            .unwrap();
        repo.merge(&[&feat_annotated], None, None).unwrap();
        assert!(repo.index().unwrap().has_conflicts());
    }

    #[test]
    fn test_resolve_all_conflicts_with_ai_auto_confirm_batch_and_single_checkpoint() {
        let tmp = TempDir::new().unwrap();
        let repo_dir = tmp.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        setup_two_file_merge_conflict(&repo_dir);

        let tool_resp_a = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "call_a",
                        "type": "function",
                        "function": {
                            "name": "submit_merge_resolution",
                            "arguments": serde_json::json!({
                                "rationale": "Combined ours and theirs in a.txt",
                                "resolved_code": "merged a\n",
                                "confidence": 0.95
                            }).to_string()
                        }
                    }]
                }
            }]
        });
        let tool_resp_b = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "call_b",
                        "type": "function",
                        "function": {
                            "name": "submit_merge_resolution",
                            "arguments": serde_json::json!({
                                "rationale": "Combined ours and theirs in b.txt",
                                "resolved_code": "merged b\n",
                                "confidence": 0.95
                            }).to_string()
                        }
                    }]
                }
            }]
        });

        let (base_url, handle) = spawn_mock_openai_server(vec![tool_resp_a, tool_resp_b]);

        let cfg = tsugi_core::types::TsugiConfig {
            merge_api_base: Some(base_url),
            merge_model: Some("mock-coder-32b".to_string()),
            conflict_verify_cmd: Some("git --version".to_string()),
            escalation_fallback_to_local: false,
            ..Default::default()
        };

        let vault = tsugi_core::SafetyVault::open(&tmp.path().join("ledger.sqlite")).unwrap();
        let engine = TsugiEngine::with_components(
            cfg,
            vault,
            tsugi_core::engine::default_backend(),
        );
        let state = engine.probe(&repo_dir).unwrap();
        assert_eq!(state.conflicts.len(), 2);

        let resolved = resolve_all_conflicts_with_ai(&engine, &repo_dir, &state, None, true)
            .expect("batch resolution should succeed");
        handle.join().unwrap();

        assert_eq!(resolved, 2);
        assert_eq!(
            std::fs::read_to_string(repo_dir.join("a.txt"))
                .unwrap()
                .replace("\r\n", "\n"),
            "merged a\n"
        );
        assert_eq!(
            std::fs::read_to_string(repo_dir.join("b.txt"))
                .unwrap()
                .replace("\r\n", "\n"),
            "merged b\n"
        );

        let repo = git2::Repository::open(&repo_dir).unwrap();
        assert!(!repo.index().unwrap().has_conflicts());

        // Verify strictly ONE outer SafetyVault checkpoint was created (no nested checkpoints).
        // Each snapshot creates one base ref plus `_head` and `_br_N` helper refs.
        let refs_out = Command::new("git")
            .args(["for-each-ref", "--format=%(refname)", "refs/tsugi/snapshots/"])
            .current_dir(&repo_dir)
            .output()
            .unwrap();
        let refs_str = String::from_utf8_lossy(&refs_out.stdout);
        let root_snapshots: Vec<&str> = refs_str
            .lines()
            .map(str::trim)
            .filter(|r| !r.is_empty() && !r.ends_with("_head") && !r.contains("_br_"))
            .collect();
        assert_eq!(
            root_snapshots.len(),
            1,
            "Expected exactly 1 outer SafetyVault checkpoint, got:\n{refs_str}"
        );
    }

    #[test]
    fn test_resolve_all_conflicts_with_ai_auto_confirm_rollback_on_verify_failure() {
        let tmp = TempDir::new().unwrap();
        let repo_dir = tmp.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        setup_two_file_merge_conflict(&repo_dir);

        let make_merge_resp = |id: &str, content: &str| {
            serde_json::json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "tool_calls": [{
                            "id": id,
                            "type": "function",
                            "function": {
                                "name": "submit_merge_resolution",
                                "arguments": serde_json::json!({
                                    "rationale": "Merged",
                                    "resolved_code": content,
                                    "confidence": 0.9
                                }).to_string()
                            }
                        }]
                    }
                }]
            })
        };
        let make_finish_resp = |id: &str| {
            serde_json::json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "tool_calls": [{
                            "id": id,
                            "type": "function",
                            "function": {
                                "name": "finish_repair",
                                "arguments": serde_json::json!({
                                    "summary": "Done"
                                }).to_string()
                            }
                        }]
                    }
                }]
            })
        };

        // 2 synthesis responses + 2 repair iterations (max_repair_iterations=2)
        let (base_url, handle) = spawn_mock_openai_server(vec![
            make_merge_resp("c1", "merged a\n"),
            make_merge_resp("c2", "merged b\n"),
            make_finish_resp("r1"),
            make_finish_resp("r2"),
        ]);

        let cfg = tsugi_core::types::TsugiConfig {
            merge_api_base: Some(base_url),
            merge_model: Some("mock-coder-32b".to_string()),
            conflict_verify_cmd: Some("git non-existent-verify-subcmd".to_string()),
            max_repair_iterations: 2,
            escalation_fallback_to_local: false,
            ..Default::default()
        };

        let vault = tsugi_core::SafetyVault::open(&tmp.path().join("ledger.sqlite")).unwrap();
        let engine = TsugiEngine::with_components(
            cfg,
            vault,
            tsugi_core::engine::default_backend(),
        );
        let state = engine.probe(&repo_dir).unwrap();

        let err = resolve_all_conflicts_with_ai(&engine, &repo_dir, &state, None, true)
            .expect_err("verification failure should return error after rollback");
        handle.join().unwrap();

        assert!(err.to_string().contains("SafetyVault") || err.to_string().contains("Verification"));

        let repo = git2::Repository::open(&repo_dir).unwrap();
        assert!(
            repo.index().unwrap().has_conflicts(),
            "Atomic SafetyVault rollback must restore unmerged conflict state"
        );
        assert!(std::fs::read_to_string(repo_dir.join("a.txt"))
            .unwrap()
            .contains("<<<<<<<"));
        assert!(std::fs::read_to_string(repo_dir.join("b.txt"))
            .unwrap()
            .contains("<<<<<<<"));
    }

    #[test]
    fn test_declined_and_zero_mutation_exits_leave_no_orphaned_snapshot() {
        let tmp = TempDir::new().unwrap();
        let repo_dir = tmp.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        setup_two_file_merge_conflict(&repo_dir);

        let vault = tsugi_core::SafetyVault::open(&tmp.path().join("ledger.sqlite")).unwrap();

        // Create a prior active snapshot that a future `tsugi undo` should target
        let prior_plan = ResolutionPlan {
            root_cause: "Prior user operation".to_string(),
            risk_tier: RiskTier::MutatingSafe,
            execution_steps: vec![ExecutionStep {
                cmd: "git status".to_string(),
                explanation: "Prior step".to_string(),
                requires_confirmation: false,
            }],
            rollback_cmd: "tsugi undo".to_string(),
            source: PlanSource::Tier0,
            confidence: 1.0,
        };
        let prior_snapshot = vault.checkpoint(&repo_dir, &prior_plan).unwrap();

        let make_merge_resp = |id: &str, content: &str| {
            serde_json::json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "tool_calls": [{
                            "id": id,
                            "type": "function",
                            "function": {
                                "name": "submit_merge_resolution",
                                "arguments": serde_json::json!({
                                    "rationale": "Merged",
                                    "resolved_code": content,
                                    "confidence": 0.9
                                }).to_string()
                            }
                        }]
                    }
                }]
            })
        };

        let (base_url, handle) = spawn_mock_openai_server(vec![
            make_merge_resp("c1", "merged a\n"),
            make_merge_resp("c2", "merged b\n"),
        ]);

        let cfg = tsugi_core::types::TsugiConfig {
            merge_api_base: Some(base_url),
            merge_model: Some("mock-coder-32b".to_string()),
            escalation_fallback_to_local: false,
            ..Default::default()
        };

        let engine = TsugiEngine::with_components(
            cfg,
            vault,
            tsugi_core::engine::default_backend(),
        );
        let state = engine.probe(&repo_dir).unwrap();

        // 1. User declines batch confirmation -> returns Ok(0) and leaves prior_snapshot intact
        let resolved = resolve_all_conflicts_with_ai_inner(
            &engine,
            &repo_dir,
            &state,
            None,
            false,
            |_synth_count, _lock_count| Ok(false),
        )
        .expect("declining batch merge should succeed with 0");
        handle.join().unwrap();
        assert_eq!(resolved, 0);

        let latest_after_decline = engine
            .vault()
            .get_latest_snapshot_for_repo(&repo_dir)
            .unwrap()
            .expect("prior snapshot must still be active");
        assert_eq!(
            latest_after_decline.id, prior_snapshot.id,
            "Declining batch merge must not leave an orphaned active snapshot hijacking tsugi undo"
        );
        assert!(std::fs::read_to_string(repo_dir.join("a.txt"))
            .unwrap()
            .contains("<<<<<<<"));

        // 2. Synthesis error in auto_confirm mode -> returns Err and leaves prior_snapshot intact
        let mut bad_cfg = engine.config().clone();
        bad_cfg.merge_api_base = Some("http://127.0.0.1:1/v1".to_string());
        let bad_vault = tsugi_core::SafetyVault::open(&tmp.path().join("ledger.sqlite")).unwrap();
        let bad_engine = TsugiEngine::with_components(
            bad_cfg,
            bad_vault,
            tsugi_core::engine::default_backend(),
        );
        let err = resolve_all_conflicts_with_ai(&bad_engine, &repo_dir, &state, None, true)
            .expect_err("unreachable endpoint should fail synthesis");
        assert!(!err.to_string().is_empty());

        let latest_after_err = bad_engine
            .vault()
            .get_latest_snapshot_for_repo(&repo_dir)
            .unwrap()
            .expect("prior snapshot must remain the latest active snapshot");
        assert_eq!(
            latest_after_err.id, prior_snapshot.id,
            "Failed synthesis exit must not leave an orphaned active snapshot"
        );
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
    }
}
