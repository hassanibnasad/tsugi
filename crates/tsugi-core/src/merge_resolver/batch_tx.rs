#[allow(unused_imports)]
use super::*;

pub(super) fn stage_resolved_paths(repo_path: &Path, paths: &[String]) -> Result<(), TsugiError> {
    let mut unique = BTreeSet::new();
    for p in paths {
        let norm = p.replace('\\', "/");
        if !norm.is_empty() && repo_path.join(&norm).exists() {
            unique.insert(norm);
        }
    }
    if unique.is_empty() {
        return Ok(());
    }

    let mut add_args: Vec<&str> = Vec::with_capacity(2 + unique.len());
    add_args.push("add");
    add_args.push("--");
    for p in &unique {
        add_args.push(p.as_str());
    }
    let out = executor::run_git_args(repo_path, &add_args, 60).map_err(|e| {
        TsugiError::ExecutionFailed {
            cmd: "git add -- <batch files>".to_string(),
            reason: e.to_string(),
        }
    })?;

    if !out.success {
        return Err(TsugiError::ExecutionFailed {
            cmd: "git add -- <batch files>".to_string(),
            reason: out.stderr.trim().to_string(),
        });
    }

    Ok(())
}

pub(super) fn make_batch_audit_plan(file_count: usize, verify_cmd: Option<&str>) -> ResolutionPlan {
    ResolutionPlan {
        root_cause: format!("Batch 3-way conflict resolution ({file_count} files)"),
        risk_tier: RiskTier::MutatingSafe,
        execution_steps: vec![ExecutionStep {
            cmd: verify_cmd
                .map(|c| format!("batch apply + verify `{c}`"))
                .unwrap_or_else(|| "batch apply".to_string()),
            explanation: "Apply synthesized conflict resolutions and verify repository".to_string(),
            requires_confirmation: false,
        }],
        rollback_cmd: "tsugi undo".to_string(),
        source: PlanSource::Tier0,
        confidence: 1.0,
    }
}

pub(super) fn rollback_and_record(
    repo_path: &Path,
    vault: &SafetyVault,
    snapshot: &SnapshotRecord,
    audit_plan: &ResolutionPlan,
    executed_cmds: &[String],
) {
    if let Err(rb_err) = vault.rollback_snapshot(repo_path, snapshot) {
        warn!("SafetyVault rollback failed for snapshot {}: {rb_err}", snapshot.id);
    }
    let _ = vault.record_execution(
        &repo_path.to_string_lossy(),
        "batch 3-way conflict resolution",
        audit_plan,
        executed_cmds,
        false,
        Some(&snapshot.id),
    );
}

pub(super) fn read_repo_file_bounded(
    repo_root: &Path,
    rel_path: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
) -> Result<String, String> {
    // Delegate to `read_tools::execute_read_only_tool` so `read_repo_file` and `read_file`
    // share one implementation and both permit reading generated lockfiles during repair.
    let (out, is_error) = read_tools::execute_read_only_tool(
        repo_root,
        &ReadOnlyToolCall::ReadFile {
            path: rel_path.to_string(),
            start: start_line,
            end: end_line,
        },
        32 * 1024,
    );
    if is_error { Err(out) } else { Ok(out) }
}

pub(crate) const EDIT_REPAIR_MAX_TOOL_TURNS: usize = REPAIR_MAX_TOOL_TURNS_PER_ITER;

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_repair_tool_action(
    repo_path: &Path,
    action: RepairToolAction,
    conflicted_set: &BTreeSet<String>,
    non_conflicted_repair_files: &mut BTreeSet<String>,
    all_repair_files: &mut BTreeSet<String>,
    inspect_char_limit: usize,
) -> (String, bool, bool) {
    match action {
        RepairToolAction::ReadRepoFile {
            path,
            start_line,
            end_line,
        } => match read_repo_file_bounded(repo_path, &path, start_line, end_line) {
            Ok(text) => (clip_chars(&text, inspect_char_limit), false, false),
            Err(err) => (err, true, false),
        },
        RepairToolAction::ReadFile { path, start, end } => {
            let (out, is_err) = read_tools::execute_read_only_tool(
                repo_path,
                &ReadOnlyToolCall::ReadFile { path, start, end },
                inspect_char_limit,
            );
            (out, is_err, false)
        }
        RepairToolAction::SearchCode { query, path } => {
            let (out, is_err) = read_tools::execute_read_only_tool(
                repo_path,
                &ReadOnlyToolCall::SearchCode { query, path },
                inspect_char_limit,
            );
            (out, is_err, false)
        }
        RepairToolAction::SearchRegex {
            query,
            path,
            case_insensitive,
        } => {
            let (out, is_err) = read_tools::execute_read_only_tool(
                repo_path,
                &ReadOnlyToolCall::SearchRegex {
                    query,
                    path,
                    case_insensitive,
                },
                inspect_char_limit,
            );
            (out, is_err, false)
        }
        RepairToolAction::ListFiles { path, pattern } => {
            let (out, is_err) = read_tools::execute_read_only_tool(
                repo_path,
                &ReadOnlyToolCall::ListFiles { path, pattern },
                inspect_char_limit,
            );
            (out, is_err, false)
        }
        RepairToolAction::GitShowCommit { sha, path } => {
            let (out, is_err) = read_tools::execute_read_only_tool(
                repo_path,
                &ReadOnlyToolCall::GitShowCommit { sha, path },
                inspect_char_limit,
            );
            (out, is_err, false)
        }
        RepairToolAction::ListAllConflicts => {
            let (out, is_err) = read_tools::execute_read_only_tool(
                repo_path,
                &ReadOnlyToolCall::ListAllConflicts,
                inspect_char_limit,
            );
            (out, is_err, false)
        }
        RepairToolAction::GitInspect { cmd } => {
            if !guardrail::is_read_only_inspection(&cmd) {
                return (
                    format!("Blocked: `{cmd}` is not a strictly read-only git inspection command"),
                    true,
                    false,
                );
            }
            match crate::executor::execute_git_command(&cmd, repo_path) {
                Ok(out) => (clip_chars(&out, inspect_char_limit), false, false),
                Err(e) => (e.to_string(), true, false),
            }
        }
        RepairToolAction::WriteRepoFile {
            path,
            content,
            rationale,
        } => {
            if contains_conflict_markers(&content) {
                return (
                    format!("Rejected write to '{path}': content contains conflict markers"),
                    true,
                    false,
                );
            }
            if content.len() > REPAIR_MAX_FILE_BYTES {
                return (
                    format!(
                        "Rejected write to '{path}': content size ({} bytes) exceeds 512 KiB limit",
                        content.len()
                    ),
                    true,
                    false,
                );
            }
            let target = match guardrail::validate_repo_relative_path(repo_path, &path) {
                Ok(p) => p,
                Err(e) => return (e.to_string(), true, false),
            };
            let norm = path.trim().replace('\\', "/");
            if !conflicted_set.contains(&norm)
                && !non_conflicted_repair_files.contains(&norm)
                && non_conflicted_repair_files.len() >= REPAIR_MAX_FILES
            {
                return (
                    format!(
                        "Rejected write to '{path}': maximum of {REPAIR_MAX_FILES} non-conflicted repair files per transaction reached"
                    ),
                    true,
                    false,
                );
            }
            if let Some(parent) = target.parent()
                && let Err(e) = std::fs::create_dir_all(parent)
            {
                return (
                    format!("Failed creating parent directories for '{path}': {e}"),
                    true,
                    false,
                );
            }
            if let Err(e) = std::fs::write(&target, &content) {
                return (format!("Failed writing '{path}': {e}"), true, false);
            }
            if !conflicted_set.contains(&norm) {
                non_conflicted_repair_files.insert(norm.clone());
            }
            all_repair_files.insert(norm);
            (format!("Wrote '{path}' ({rationale})"), false, false)
        }
        RepairToolAction::PatchRepoFile {
            path,
            search,
            replace,
            rationale,
        } => {
            if search.is_empty() {
                return (
                    "Error: `search` string must not be empty".to_string(),
                    true,
                    false,
                );
            }
            let target = match guardrail::validate_repo_relative_path(repo_path, &path) {
                Ok(p) => p,
                Err(e) => return (e.to_string(), true, false),
            };
            let existing = match std::fs::read_to_string(&target) {
                Ok(c) => c,
                Err(e) => {
                    return (
                        format!("Failed reading '{path}' for patch: {e}"),
                        true,
                        false,
                    );
                }
            };
            let count = existing.matches(&search).count();
            if count == 0 {
                return (
                    format!(
                        "Error: `search` string matched 0 times in '{path}'. Call `read_file` and retry with an exact substring."
                    ),
                    true,
                    false,
                );
            }
            if count > 1 {
                return (
                    format!(
                        "Error: `search` string matched {count} times in '{path}'. Provide a more specific unique `search` block and retry."
                    ),
                    true,
                    false,
                );
            }
            let updated = existing.replacen(&search, &replace, 1);
            if contains_conflict_markers(&updated) {
                return (
                    format!("Rejected patch to '{path}': resulting file contains conflict markers"),
                    true,
                    false,
                );
            }
            if updated.len() > REPAIR_MAX_FILE_BYTES {
                return (
                    format!(
                        "Rejected patch to '{path}': resulting file size ({} bytes) exceeds 512 KiB limit",
                        updated.len()
                    ),
                    true,
                    false,
                );
            }
            let norm = path.trim().replace('\\', "/");
            if !conflicted_set.contains(&norm)
                && !non_conflicted_repair_files.contains(&norm)
                && non_conflicted_repair_files.len() >= REPAIR_MAX_FILES
            {
                return (
                    format!(
                        "Rejected patch to '{path}': maximum of {REPAIR_MAX_FILES} non-conflicted repair files per transaction reached"
                    ),
                    true,
                    false,
                );
            }
            if let Err(e) = std::fs::write(&target, &updated) {
                return (format!("Failed writing patched '{path}': {e}"), true, false);
            }
            if !conflicted_set.contains(&norm) {
                non_conflicted_repair_files.insert(norm.clone());
            }
            all_repair_files.insert(norm);
            (format!("Patched '{path}' ({rationale})"), false, false)
        }
        RepairToolAction::FinishRepair { summary } => (
            format!("Finished repair iteration: {summary}"),
            false,
            true,
        ),
    }
}

/// Phase 2 (Transactional): Apply all synthesized files and lockfiles in one batch under
/// `SafetyVault` checkpoint protection, run repo-wide verification, execute a bounded
/// tool-calling repair loop on `Escalated` routes when verification fails, stage on success,
/// or atomically roll back via `SafetyVault` on unrecoverable failure.
pub fn apply_verify_and_repair_batch(
    repo_path: &Path,
    state: &RepoState,
    plan: &BatchSynthesisPlan,
    vault: &SafetyVault,
    existing_snapshot: Option<&SnapshotRecord>,
    config: &TsugiConfig,
) -> Result<BatchMergeResult, TsugiError> {
    if plan.syntheses.is_empty() && plan.lockfiles.is_empty() {
        return Ok(BatchMergeResult {
            resolved_files: Vec::new(),
            repair_files: Vec::new(),
            lockfiles_handled: Vec::new(),
            lockfile_outcomes: Vec::new(),
            deterministic_files: plan.deterministic_files.clone(),
            verify_command: None,
            repair_iterations_used: 0,
            rolled_back: false,
        });
    }

    let pre_affected: Vec<String> = plan
        .syntheses
        .iter()
        .map(|s| s.file_path.replace('\\', "/"))
        .chain(plan.lockfiles.iter().map(|l| l.path.replace('\\', "/")))
        .collect();
    let pre_targets = detect_targeted_verifications(repo_path, &pre_affected, config);
    let pre_verify_opt = if pre_targets.is_empty() {
        None
    } else {
        Some(format_verification_targets_summary(&pre_targets))
    };
    let mut audit_plan = make_batch_audit_plan(
        plan.syntheses.len() + plan.lockfiles.len(),
        pre_verify_opt.as_deref(),
    );

    let snapshot = match existing_snapshot {
        Some(s) => s.clone(),
        None => vault.checkpoint(repo_path, &audit_plan)?,
    };

    let mut resolved_files = Vec::with_capacity(plan.syntheses.len());
    let mut lockfiles_handled = Vec::with_capacity(plan.lockfiles.len());
    let mut lockfile_outcomes = Vec::with_capacity(plan.lockfiles.len());
    let mut executed_cmds = Vec::new();

    // 1. Write ALL synthesized files in one batch before running verification
    for s in &plan.syntheses {
        if contains_conflict_markers(&s.resolved_content) {
            rollback_and_record(repo_path, vault, &snapshot, &audit_plan, &executed_cmds);
            return Err(TsugiError::PolicyViolation(format!(
                "Refusing to apply '{}' — conflict markers still present",
                s.file_path
            )));
        }
        let target = match guardrail::validate_repo_relative_path(repo_path, &s.file_path) {
            Ok(p) => p,
            Err(e) => {
                rollback_and_record(repo_path, vault, &snapshot, &audit_plan, &executed_cmds);
                return Err(e);
            }
        };
        if let Some(parent) = target.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            rollback_and_record(repo_path, vault, &snapshot, &audit_plan, &executed_cmds);
            return Err(TsugiError::ExecutionFailed {
                cmd: format!("mkdir for {}", s.file_path),
                reason: e.to_string(),
            });
        }
        if let Err(e) = std::fs::write(&target, &s.resolved_content) {
            rollback_and_record(repo_path, vault, &snapshot, &audit_plan, &executed_cmds);
            return Err(TsugiError::ExecutionFailed {
                cmd: format!("write {}", s.file_path),
                reason: e.to_string(),
            });
        }
        resolved_files.push(s.file_path.replace('\\', "/"));
    }

    // 2. Clear markers and safely regenerate generated lockfiles before running verification
    for lf in &plan.lockfiles {
        let outcome = match handle_conflicted_lockfile(repo_path, &lf.path) {
            Ok(o) => o,
            Err(e) => {
                rollback_and_record(repo_path, vault, &snapshot, &audit_plan, &executed_cmds);
                return Err(e);
            }
        };
        lockfiles_handled.push(outcome.path.clone());
        lockfile_outcomes.push(outcome);
    }

    // 3. Detect targeted verification commands after writing resolved manifests
    let mut affected_paths = resolved_files.clone();
    affected_paths.extend(lockfiles_handled.iter().cloned());
    let verify_targets = detect_targeted_verifications(repo_path, &affected_paths, config);

    if verify_targets.is_empty() {
        let mut to_stage = resolved_files.clone();
        to_stage.extend(lockfiles_handled.iter().cloned());
        if let Err(e) = stage_resolved_paths(repo_path, &to_stage) {
            rollback_and_record(repo_path, vault, &snapshot, &audit_plan, &executed_cmds);
            return Err(e);
        }
        let _ = vault.record_execution(
            &repo_path.to_string_lossy(),
            "batch 3-way conflict resolution",
            &audit_plan,
            &executed_cmds,
            true,
            Some(&snapshot.id),
        );
        return Ok(BatchMergeResult {
            resolved_files,
            repair_files: Vec::new(),
            lockfiles_handled,
            lockfile_outcomes,
            deterministic_files: plan.deterministic_files.clone(),
            verify_command: None,
            repair_iterations_used: 0,
            rolled_back: false,
        });
    }

    let verify_summary = format_verification_targets_summary(&verify_targets);
    audit_plan = make_batch_audit_plan(
        plan.syntheses.len() + plan.lockfiles.len(),
        Some(&verify_summary),
    );

    // 4. Run initial targeted verification
    executed_cmds.push(verify_summary.clone());
    let (passed, mut active_cmd_label, mut last_outcome) =
        match run_verification_targets(&verify_targets) {
            Ok(res) => res,
            Err(e) => {
                rollback_and_record(repo_path, vault, &snapshot, &audit_plan, &executed_cmds);
                return Err(e);
            }
        };

    if passed {
        let mut to_stage = resolved_files.clone();
        to_stage.extend(lockfiles_handled.iter().cloned());
        if let Err(e) = stage_resolved_paths(repo_path, &to_stage) {
            rollback_and_record(repo_path, vault, &snapshot, &audit_plan, &executed_cmds);
            return Err(e);
        }
        let _ = vault.record_execution(
            &repo_path.to_string_lossy(),
            "batch 3-way conflict resolution",
            &audit_plan,
            &executed_cmds,
            true,
            Some(&snapshot.id),
        );
        return Ok(BatchMergeResult {
            resolved_files,
            repair_files: Vec::new(),
            lockfiles_handled,
            lockfile_outcomes,
            deterministic_files: plan.deterministic_files.clone(),
            verify_command: Some(verify_summary),
            repair_iterations_used: 0,
            rolled_back: false,
        });
    }

    // 5. Verification failed: check whether escalated repair is available
    let repair_route =
        select_inference_route(EscalationTaskKind::FailedVerificationRepair, state, config);
    let repair_endpoint = match repair_route {
        InferenceRoute::Escalated(ep) => ep,
        InferenceRoute::Local1_5B => {
            let local_budgets = resolve_inference_budgets(&InferenceRoute::Local1_5B, config);
            rollback_and_record(repo_path, vault, &snapshot, &audit_plan, &executed_cmds);
            return Err(TsugiError::ExecutionFailed {
                cmd: active_cmd_label,
                reason: format!(
                    "Verification failed and no escalated repair backend is configured; SafetyVault rolled back all changes.\n{}",
                    last_outcome.combined_output_tail(local_budgets.verify_tail_char_limit)
                ),
            });
        }
    };

    let repair_budgets =
        resolve_inference_budgets(&InferenceRoute::Escalated(repair_endpoint.clone()), config);
    let max_iters = config.effective_repair_iterations();
    let conflicted_set: BTreeSet<String> = resolved_files.iter().cloned().collect();
    let mut non_conflicted_repair_files: BTreeSet<String> = BTreeSet::new();
    let mut all_repair_files: BTreeSet<String> = BTreeSet::new();

    for iter in 1..=max_iters {
        let iter_prompt = format!(
            "VERIFICATION_COMMAND: {}\nEXIT_CODE: {:?}\nREPAIR_ITERATION: {}/{}\n\n\
RESOLVED_CONFLICT_FILES:\n{}\n\n\
REPAIR_FILES_SO_FAR:\n{}\n\n\
VERIFICATION_OUTPUT:\n{}\n\n\
Inspect the failure, fix broken callers/imports/types using `patch_repo_file` or `write_repo_file`, and call `finish_repair` when ready to re-verify.",
            active_cmd_label,
            last_outcome.exit_code,
            iter,
            max_iters,
            if resolved_files.is_empty() {
                "(none)".to_string()
            } else {
                resolved_files.join(", ")
            },
            if all_repair_files.is_empty() {
                "(none)".to_string()
            } else {
                all_repair_files
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            },
            last_outcome.combined_output_tail(repair_budgets.verify_tail_char_limit),
        );

        let mut conversation = vec![ToolTurnMessage::User(iter_prompt)];

        for _turn in 0..REPAIR_MAX_TOOL_TURNS_PER_ITER {
            let resp = match backend_client::query_merge_or_repair_tools(
                &repair_endpoint,
                REPAIR_SYSTEM_PROMPT,
                &conversation,
                repair_budgets.merge_generation_tokens,
                config,
            ) {
                Ok(r) => r,
                Err(e) => {
                    rollback_and_record(repo_path, vault, &snapshot, &audit_plan, &executed_cmds);
                    return Err(TsugiError::ExecutionFailed {
                        cmd: active_cmd_label,
                        reason: format!(
                            "Repair endpoint error on iteration {iter}; SafetyVault rolled back all changes: {e}"
                        ),
                    });
                }
            };

            let tool_calls = resp.tool_calls.clone();
            conversation.push(ToolTurnMessage::Assistant {
                text: resp.text,
                tool_calls: tool_calls.clone(),
            });

            if tool_calls.is_empty() {
                break;
            }

            let mut finish_requested = false;
            for call in &tool_calls {
                let (content, is_error, is_finish) =
                    match backend_client::parse_repair_tool_call(call) {
                        Ok(action) => execute_repair_tool_action(
                            repo_path,
                            action,
                            &conflicted_set,
                            &mut non_conflicted_repair_files,
                            &mut all_repair_files,
                            repair_budgets.inspect_char_limit,
                        ),
                        Err(e) => (e.to_string(), true, false),
                    };
                conversation.push(ToolTurnMessage::ToolResult {
                    tool_call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    content,
                    is_error,
                });
                if is_finish {
                    finish_requested = true;
                }
            }

            if finish_requested {
                break;
            }
        }

        // Re-run targeted verification after this repair iteration
        executed_cmds.push(verify_summary.clone());
        let (next_passed, next_label, next_outcome) =
            match run_verification_targets(&verify_targets) {
                Ok(res) => res,
                Err(e) => {
                    rollback_and_record(repo_path, vault, &snapshot, &audit_plan, &executed_cmds);
                    return Err(e);
                }
            };
        active_cmd_label = next_label;
        last_outcome = next_outcome;

        if next_passed {
            let mut to_stage = resolved_files.clone();
            to_stage.extend(all_repair_files.iter().cloned());
            to_stage.extend(lockfiles_handled.iter().cloned());
            if let Err(e) = stage_resolved_paths(repo_path, &to_stage) {
                rollback_and_record(repo_path, vault, &snapshot, &audit_plan, &executed_cmds);
                return Err(e);
            }
            let _ = vault.record_execution(
                &repo_path.to_string_lossy(),
                "batch 3-way conflict resolution",
                &audit_plan,
                &executed_cmds,
                true,
                Some(&snapshot.id),
            );
            return Ok(BatchMergeResult {
                resolved_files,
                repair_files: all_repair_files.into_iter().collect(),
                lockfiles_handled,
                lockfile_outcomes,
                deterministic_files: plan.deterministic_files.clone(),
                verify_command: Some(verify_summary),
                repair_iterations_used: iter,
                rolled_back: false,
            });
        }
    }

    // Bounded retries exhausted -> atomic rollback
    rollback_and_record(repo_path, vault, &snapshot, &audit_plan, &executed_cmds);
    Err(TsugiError::ExecutionFailed {
        cmd: active_cmd_label,
        reason: format!(
            "Verification failed after {max_iters} repair iteration(s); SafetyVault atomically rolled back all changes.\n{}",
            last_outcome.combined_output_tail(repair_budgets.verify_tail_char_limit)
        ),
    })
}

/// Convenience headless entry point combining Phase 1 (`synthesize_batch_conflicts`)
/// and Phase 2 (`apply_verify_and_repair_batch`) in a single atomic `SafetyVault` transaction.
pub fn resolve_and_verify_batch(
    repo_path: &Path,
    state: &RepoState,
    target_conflicts: &[ConflictEntry],
    vault: &SafetyVault,
    config: &TsugiConfig,
) -> Result<BatchMergeResult, TsugiError> {
    let plan = synthesize_batch_conflicts(repo_path, state, target_conflicts, config)?;
    apply_verify_and_repair_batch(repo_path, state, &plan, vault, None, config)
}

/// Outcome of a transactional interactive/headless batch conflict resolution workflow.
#[derive(Debug)]
pub enum BatchTransactionOutcome {
    /// Batch synthesis applied, verified, and staged under the single outer checkpoint.
    Applied {
        tree_resolved: usize,
        result: BatchMergeResult,
    },
    /// Handled via tree conflicts or interactive fallback without batch apply.
    ResolvedWithoutBatch { resolved_count: usize },
    /// User declined batch preview; any prior checkpoint was rolled back cleanly.
    Declined { restored_snapshot: bool },
}

/// Orchestrate a single outer `SafetyVault` checkpoint across optional tree-conflict
/// resolution, batch synthesis, optional interactive fallback, preview/confirmation, and
/// atomic apply/verify/repair. Callers never manage checkpoints or rollbacks directly.
#[allow(clippy::too_many_arguments)]
pub fn run_batch_conflict_transaction<FTree, FFallback, FConfirm, E>(
    repo_path: &Path,
    state: &RepoState,
    tree_conflicts: &[ConflictEntry],
    batch_targets: &[ConflictEntry],
    vault: &SafetyVault,
    config: &TsugiConfig,
    auto_confirm: bool,
    mut on_tree_conflicts: FTree,
    mut on_synthesis_fallback: FFallback,
    mut on_confirm_batch: FConfirm,
) -> Result<BatchTransactionOutcome, E>
where
    FTree: FnMut(&[ConflictEntry]) -> Result<usize, E>,
    FFallback: FnMut(&[ConflictEntry], &TsugiError) -> Result<usize, E>,
    FConfirm: FnMut(&BatchSynthesisPlan) -> Result<bool, E>,
    E: From<TsugiError>,
{
    let checkpoint_plan = make_batch_audit_plan(tree_conflicts.len() + batch_targets.len(), None);
    let mut snapshot: Option<SnapshotRecord> = None;

    let mut tree_resolved = 0usize;
    if !auto_confirm && !tree_conflicts.is_empty() {
        snapshot = Some(vault.checkpoint(repo_path, &checkpoint_plan)?);
        match on_tree_conflicts(tree_conflicts) {
            Ok(n) => tree_resolved = n,
            Err(e) => {
                if let Some(ref snap) = snapshot {
                    let _ = vault.rollback_snapshot(repo_path, snap);
                }
                return Err(e);
            }
        }
    }

    if batch_targets.is_empty() {
        if tree_resolved == 0
            && let Some(ref snap) = snapshot
        {
            vault.rollback_snapshot(repo_path, snap)?;
        }
        return Ok(BatchTransactionOutcome::ResolvedWithoutBatch {
            resolved_count: tree_resolved,
        });
    }

    let batch_plan = match synthesize_batch_conflicts(repo_path, state, batch_targets, config) {
        Ok(plan) => plan,
        Err(synth_err) => {
            if auto_confirm {
                if let Some(ref snap) = snapshot {
                    let _ = vault.rollback_snapshot(repo_path, snap);
                }
                return Err(E::from(synth_err));
            }
            if snapshot.is_none() {
                snapshot = Some(vault.checkpoint(repo_path, &checkpoint_plan)?);
            }
            let fallback_resolved = match on_synthesis_fallback(batch_targets, &synth_err) {
                Ok(n) => n,
                Err(e) => {
                    if let Some(ref snap) = snapshot {
                        let _ = vault.rollback_snapshot(repo_path, snap);
                    }
                    return Err(e);
                }
            };
            let total = tree_resolved + fallback_resolved;
            if total == 0
                && let Some(ref snap) = snapshot
            {
                vault.rollback_snapshot(repo_path, snap)?;
            }
            return Ok(BatchTransactionOutcome::ResolvedWithoutBatch {
                resolved_count: total,
            });
        }
    };

    if batch_plan.syntheses.is_empty() && batch_plan.lockfiles.is_empty() {
        if tree_resolved == 0
            && let Some(ref snap) = snapshot
        {
            vault.rollback_snapshot(repo_path, snap)?;
        }
        return Ok(BatchTransactionOutcome::ResolvedWithoutBatch {
            resolved_count: tree_resolved,
        });
    }

    if !auto_confirm {
        let approved = match on_confirm_batch(&batch_plan) {
            Ok(yes) => yes,
            Err(e) => {
                if let Some(ref snap) = snapshot {
                    let _ = vault.rollback_snapshot(repo_path, snap);
                }
                return Err(e);
            }
        };
        if !approved {
            let restored = if let Some(ref snap) = snapshot {
                vault.rollback_snapshot(repo_path, snap)?;
                true
            } else {
                false
            };
            return Ok(BatchTransactionOutcome::Declined {
                restored_snapshot: restored,
            });
        }
    }

    let active_snapshot = match snapshot {
        Some(s) => s,
        None => vault.checkpoint(repo_path, &checkpoint_plan)?,
    };

    let result = apply_verify_and_repair_batch(
        repo_path,
        state,
        &batch_plan,
        vault,
        Some(&active_snapshot),
        config,
    )?;

    Ok(BatchTransactionOutcome::Applied {
        tree_resolved,
        result,
    })
}

