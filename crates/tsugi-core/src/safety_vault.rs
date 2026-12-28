//! # Safety Vault: Unified Snapshot & Audit Subsystem
//!
//! Encapsulates both zero-cost shadow Git snapshots and the SQLite audit ledger
//! into a single deep module. Callers never handle the database connection or
//! Git ref plumbing directly.
//!
//! ## How It Works
//!
//! 1. **Zero-Side-Effect Checkpoints**: Before executing mutating commands,
//!    `checkpoint` captures the HEAD SHA and runs `git stash create` to generate
//!    a dangling commit for unstaged/untracked changes.
//! 2. **Ref-Pinned Storage**: Stash objects are pinned under `refs/tsugi/snapshots/<timestamp>_<id>`
//!    so Git garbage collection never deletes them.
//! 3. **Audit Ledger Sync**: Metadata, plan details, executed commands, and rollback
//!    status are recorded atomically in the local SQLite ledger.
//! 4. **Instant Rollback**: `rollback_latest` or `rollback_snapshot` restores HEAD and
//!    re-applies dirty working tree state while marking the audit record as rolled back.

use std::collections::BTreeSet;
use std::path::{Component, Path};

use chrono::Utc;
use git2::Repository;
use tracing::{debug, info, warn};

use crate::executor;
pub use crate::ledger::{
    ConflictSnapshotMetadata, Ledger, OngoingOpFileEntry, OperationRecord, UnmergedIndexEntry,
};
use crate::types::{ResolutionPlan, SessionTurn, SnapshotRecord, TsugiError};

/// Unified safety vault managing shadow git snapshots and operation audit trail.
pub struct SafetyVault {
    ledger: Ledger,
}

/// Normalize a repository path for cross-platform, slash-consistent database recording and querying.
pub fn normalize_repo_path(path: &Path) -> String {
    if let Ok(repo) = Repository::discover(path) {
        if let Some(workdir) = repo.workdir() {
            let s = workdir.to_string_lossy().replace('\\', "/");
            return s.trim_end_matches('/').to_string();
        }
        let s = repo.path().to_string_lossy().replace('\\', "/");
        return s.trim_end_matches('/').to_string();
    }
    path.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_string()
}

impl SafetyVault {
    /// Open the safety vault with a ledger at the default path (`~/.tsugi/ledger.sqlite`).
    pub fn open_default() -> Result<Self, TsugiError> {
        let ledger = Ledger::open_default()?;
        Ok(Self { ledger })
    }

    /// Open the safety vault with a ledger at a specified path.
    pub fn open(db_path: &Path) -> Result<Self, TsugiError> {
        let ledger = Ledger::open(db_path)?;
        Ok(Self { ledger })
    }

    /// Construct a safety vault from an existing ledger instance.
    pub fn from_ledger(ledger: Ledger) -> Self {
        Self { ledger }
    }

    /// Create a zero-cost shadow snapshot before executing a plan.
    ///
    /// Records HEAD commit SHA, creates a stash object for dirty working tree state,
    /// stores a protective git ref, and logs the snapshot in the audit ledger.
    pub fn checkpoint(
        &self,
        repo_path: &Path,
        plan: &ResolutionPlan,
    ) -> Result<SnapshotRecord, TsugiError> {
        let repo = Repository::discover(repo_path).map_err(|e| {
            TsugiError::SnapshotFailed(format!("Failed to open repository: {e}"))
        })?;
        let repo_root = repo.workdir().unwrap_or_else(|| repo.path()).to_path_buf();
        let norm_path = normalize_repo_path(repo_path);

        // 1. Capture HEAD SHA, symbolic branch ref, and ongoing-op state
        let head_sha = repo
            .head()
            .ok()
            .and_then(|h| h.target())
            .map(|oid| oid.to_string())
            .unwrap_or_else(|| "unborn".to_string());
        let head_symbolic_ref = if repo.head_detached().unwrap_or(false) {
            None
        } else {
            repo.find_reference("HEAD")
                .ok()
                .and_then(|r| r.symbolic_target().ok().flatten().map(|s| s.to_string()))
        };
        let had_ongoing_op = repo.state() != git2::RepositoryState::Clean;

        debug!(
            "SafetyVault checkpoint: HEAD = {}, symbolic_ref = {:?}, ongoing_op = {}",
            head_sha, head_symbolic_ref, had_ongoing_op
        );

        // 1b. Capture unmerged index stages (:1:/:2:/:3:), pre-existing untracked files,
        // and active .git/ ongoing-op state BEFORE create_stash_object / create_conflict_snapshot_object.
        let unmerged_entries = capture_unmerged_index_entries(&repo)?;
        let pre_existing_untracked = list_untracked_files(&repo_root)?;
        let ongoing_op_files = if had_ongoing_op {
            capture_ongoing_op_files(repo.path())?
        } else {
            Vec::new()
        };

        // 2. Create stash commit object for working tree without modifying index/refs
        let stash_sha = create_stash_object(&repo_root, &head_sha)?;

        // 3. Store the stash object and head SHA under protective refs so GC does not collect them
        let timestamp = Utc::now().format("%Y%m%d_%H%M%S").to_string();
        let snapshot_id = uuid::Uuid::new_v4().to_string();

        if let Some(ref sha) = stash_sha {
            let ref_name = format!("refs/tsugi/snapshots/{timestamp}_{id}", id = &snapshot_id[..8]);
            let oid = git2::Oid::from_str(sha).map_err(|e| {
                TsugiError::SnapshotFailed(format!("Invalid stash SHA: {e}"))
            })?;
            repo.reference(&ref_name, oid, true, "tsugi snapshot")
                .map_err(|e| {
                    TsugiError::SnapshotFailed(format!("Failed to create snapshot ref: {e}"))
                })?;
            info!("SafetyVault: pinned stash ref {} -> {}", ref_name, sha);
        }

        // Pin HEAD ref even on a clean tree so git gc never collects pre-reset commit
        if head_sha != "unborn"
            && let Ok(head_oid) = git2::Oid::from_str(&head_sha) {
                let head_ref_name = format!("refs/tsugi/snapshots/{timestamp}_{id}_head", id = &snapshot_id[..8]);
                let _ = repo.reference(&head_ref_name, head_oid, true, "tsugi head snapshot");
                info!("SafetyVault: pinned head ref {} -> {}", head_ref_name, head_sha);
            }

        // Capture and pin all local branch tips so multi-branch plans (e.g. switch main && merge)
        // can restore target branch refs cleanly on undo.
        let mut branch_refs = Vec::new();
        if let Ok(branches) = repo.branches(Some(git2::BranchType::Local)) {
            for (idx, branch_res) in branches.enumerate() {
                if let Ok((branch, _)) = branch_res
                    && let (Ok(ref_name), Some(oid)) = (branch.get().name(), branch.get().target())
                {
                    let sha = oid.to_string();
                    branch_refs.push((ref_name.to_string(), sha));
                    let pin_name = format!(
                        "refs/tsugi/snapshots/{timestamp}_{id}_br_{idx}",
                        id = &snapshot_id[..8]
                    );
                    let _ = repo.reference(&pin_name, oid, true, "tsugi branch snapshot");
                }
            }
        }

        // 4. Record snapshot in audit ledger with normalized repository path
        let record = SnapshotRecord {
            id: snapshot_id,
            timestamp: Utc::now().to_rfc3339(),
            repo_path: norm_path,
            head_sha,
            head_symbolic_ref,
            had_ongoing_op,
            stash_sha,
            plan_summary: plan.root_cause.clone(),
            rolled_back: false,
            branch_refs,
        };

        self.ledger.insert_snapshot(&record)?;
        let conflict_meta = ConflictSnapshotMetadata {
            snapshot_id: record.id.clone(),
            unmerged_entries,
            pre_existing_untracked,
            ongoing_op_files,
        };
        self.ledger.save_conflict_metadata(&conflict_meta)?;
        info!("SafetyVault: checkpoint created with ID {}", record.id);

        Ok(record)
    }

    /// Roll back the most recent un-reverted snapshot for the given repository.
    ///
    /// Returns `Some(SnapshotRecord)` if rolled back, or `None` if no snapshot was pending.
    pub fn rollback_latest(&self, repo_path: &Path) -> Result<Option<SnapshotRecord>, TsugiError> {
        let norm_path = normalize_repo_path(repo_path);
        let latest = self.ledger.get_latest_snapshot(Some(&norm_path))?;
        if let Some(snapshot) = latest {
            let repo = Repository::discover(repo_path).map_err(|e| {
                TsugiError::SnapshotFailed(format!("Failed to locate repository: {e}"))
            })?;
            let repo_root = repo.workdir().unwrap_or_else(|| repo.path()).to_path_buf();
            self.rollback_snapshot(&repo_root, &snapshot)?;
            Ok(Some(snapshot))
        } else {
            Ok(None)
        }
    }

    /// Roll back a specific snapshot record by resetting HEAD, reapplying stash, and marking rolled back.
    pub fn rollback_snapshot(
        &self,
        repo_path: &Path,
        snapshot: &SnapshotRecord,
    ) -> Result<(), TsugiError> {
        info!("SafetyVault: rolling back snapshot {}", snapshot.id);

        let repo = Repository::discover(repo_path).map_err(|e| {
            TsugiError::SnapshotFailed(format!("Failed to locate repository: {e}"))
        })?;
        let repo_root_buf = repo.workdir().unwrap_or_else(|| repo.path()).to_path_buf();
        let repo_root = repo_root_buf.as_path();
        let git_dir = repo.path().to_path_buf();

        // 1. Clean up any interrupted multi-step operation introduced after snapshot
        if !snapshot.had_ongoing_op {
            for dir_name in ["rebase-merge", "rebase-apply"] {
                let p = git_dir.join(dir_name);
                if p.exists() {
                    let _ = std::fs::remove_dir_all(&p);
                }
            }
            for file_name in [
                "MERGE_HEAD",
                "CHERRY_PICK_HEAD",
                "REVERT_HEAD",
                "SQUASH_MSG",
                "MERGE_MSG",
            ] {
                let p = git_dir.join(file_name);
                if p.exists() {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }

        // 1b. Restore all pre-operation local branch tips (e.g., if plan switched to main and merged)
        for (ref_name, sha) in &snapshot.branch_refs {
            match executor::run_git_args(repo_root, &["update-ref", ref_name, sha], 30) {
                Ok(out) if !out.success => {
                    warn!(
                        "SafetyVault: failed to restore branch ref {ref_name} -> {sha}: {}",
                        out.stderr.trim()
                    );
                }
                Err(e) => {
                    warn!("SafetyVault: error restoring branch ref {ref_name} -> {sha}: {e}");
                }
                _ => {}
            }
        }

        // 2. Restore original branch ref or detached HEAD before resetting
        if snapshot.head_sha != "unborn" {
            if let Some(ref sym_ref) = snapshot.head_symbolic_ref {
                match executor::run_git_args(
                    repo_root,
                    &["update-ref", sym_ref, &snapshot.head_sha],
                    30,
                ) {
                    Ok(out) if !out.success => {
                        warn!(
                            "SafetyVault: failed to restore symbolic ref target {sym_ref}: {}",
                            out.stderr.trim()
                        );
                    }
                    Err(e) => warn!("SafetyVault: error updating {sym_ref}: {e}"),
                    _ => {}
                }
                match executor::run_git_args(repo_root, &["symbolic-ref", "HEAD", sym_ref], 30) {
                    Ok(out) if !out.success => {
                        warn!(
                            "SafetyVault: failed to restore HEAD symbolic ref to {sym_ref}: {}",
                            out.stderr.trim()
                        );
                    }
                    Err(e) => warn!("SafetyVault: error setting HEAD symbolic ref: {e}"),
                    _ => {}
                }
            } else {
                // Use `update-ref --no-deref HEAD` instead of `checkout --detach` so detached
                // conflict rollbacks don't warn on unmerged index entries before `reset --hard`.
                match executor::run_git_args(
                    repo_root,
                    &["update-ref", "--no-deref", "HEAD", &snapshot.head_sha],
                    30,
                ) {
                    Ok(out) if !out.success => {
                        warn!(
                            "SafetyVault: failed to detach HEAD at {}: {}",
                            snapshot.head_sha,
                            out.stderr.trim()
                        );
                    }
                    Err(e) => warn!("SafetyVault: error detaching HEAD: {e}"),
                    _ => {}
                }
            }

            let output = executor::run_git_args(
                repo_root,
                &["reset", "--hard", &snapshot.head_sha],
                60,
            )
            .map_err(|e| TsugiError::ExecutionFailed {
                cmd: "git reset --hard".to_string(),
                reason: e.to_string(),
            })?;

            if !output.success {
                return Err(TsugiError::ExecutionFailed {
                    cmd: "git reset --hard".to_string(),
                    reason: output.stderr,
                });
            }
        }

        // 2. Re-apply stash commit object if one was created
        if let Some(ref stash_sha) = snapshot.stash_sha {
            // Restore untracked files from stash parent 3 if present
            if let Ok(u_parent) = rev_parse(repo_root, &format!("{stash_sha}^3")) {
                debug!("SafetyVault: restoring untracked files from stash parent 3: {u_parent}");
                if let Ok(out) = executor::run_git_args(
                    repo_root,
                    &["checkout", &u_parent, "--", "."],
                    60,
                ) && !out.success
                {
                    warn!(
                        "SafetyVault: checkout untracked files warning: {}",
                        out.stderr.trim()
                    );
                }
            }

            // Check if this is a standard stash (has at least 2 parents)
            let is_standard_stash = rev_parse(repo_root, &format!("{stash_sha}^2")).is_ok();

            if is_standard_stash {
                let output = executor::run_git_args(repo_root, &["stash", "apply", stash_sha], 60)
                    .map_err(|e| TsugiError::ExecutionFailed {
                        cmd: "git stash apply".to_string(),
                        reason: e.to_string(),
                    })?;

                if !output.success {
                    warn!(
                        "SafetyVault: stash apply had issues (expected if tree was clean): {}",
                        output.stderr.trim()
                    );
                }
            } else {
                // For conflict snapshots, checkout the commit tree directly to restore working tree
                debug!("SafetyVault: restoring working tree directly from conflict commit: {stash_sha}");
                let output = executor::run_git_args(
                    repo_root,
                    &["checkout", stash_sha, "--", "."],
                    60,
                )
                .map_err(|e| TsugiError::ExecutionFailed {
                    cmd: format!("git checkout {stash_sha} -- ."),
                    reason: e.to_string(),
                })?;

                if !output.success {
                    warn!(
                        "SafetyVault: checkout tree warning: {}",
                        output.stderr.trim()
                    );
                }
            }
        }

        // 2b. Restore extended conflict/untracked/ongoing-op state if captured
        if let Some(meta) = self.ledger.get_conflict_metadata(&snapshot.id)? {
            let had_conflict_stash = snapshot
                .stash_sha
                .as_ref()
                .map(|sha| rev_parse(repo_root, &format!("{sha}^2")).is_err())
                .unwrap_or(false);

            // Restore unmerged :1:/:2:/:3: entries (and unstage pre-existing untracked files
            // that `create_conflict_snapshot_object` captured via `git add -A`).
            if !meta.unmerged_entries.is_empty()
                || (had_conflict_stash && !meta.pre_existing_untracked.is_empty())
            {
                restore_unmerged_index_entries(
                    repo_root,
                    &meta.unmerged_entries,
                    if had_conflict_stash {
                        &meta.pre_existing_untracked
                    } else {
                        &[]
                    },
                )?;
            }

            // Delete any untracked files created after the snapshot
            delete_post_snapshot_untracked(repo_root, &meta.pre_existing_untracked)?;

            // Recreate .git/ ongoing-op state files (MERGE_HEAD, rebase-merge/*, etc.)
            if snapshot.had_ongoing_op && !meta.ongoing_op_files.is_empty() {
                restore_ongoing_op_files(&git_dir, &meta.ongoing_op_files)?;
            }
        }

        // 3. Mark rolled back in ledger
        self.ledger.mark_rolled_back(&snapshot.id)?;
        info!("SafetyVault: snapshot {} restored successfully", snapshot.id);

        Ok(())
    }

    /// Record a resolution operation into the audit ledger.
    pub fn record_execution(
        &self,
        repo_path: &str,
        user_intent: &str,
        plan: &ResolutionPlan,
        executed_commands: &[String],
        success: bool,
        snapshot_id: Option<&str>,
    ) -> Result<(), TsugiError> {
        let norm_path = normalize_repo_path(Path::new(repo_path));
        self.ledger.record_operation(
            &norm_path,
            user_intent,
            &plan.source.to_string(),
            &plan.risk_tier.to_string(),
            executed_commands,
            success,
            snapshot_id,
        )
    }

    /// Query recent operations for audit history or DPO training.
    pub fn recent_operations(
        &self,
        repo_path: Option<&str>,
        limit: usize,
    ) -> Result<Vec<OperationRecord>, TsugiError> {
        let norm_path = repo_path.map(|p| normalize_repo_path(Path::new(p)));
        self.ledger.recent_operations(norm_path.as_deref(), limit)
    }

    /// Persist a conversational REPL turn scoped to the normalized repository root.
    pub fn save_session_turn(
        &self,
        repo_path: &Path,
        turn: &SessionTurn,
    ) -> Result<(), TsugiError> {
        let norm_path = normalize_repo_path(repo_path);
        self.ledger.insert_session_turn(&norm_path, turn)
    }

    /// Load up to `limit` most recent persisted REPL turns for `repo_path` (oldest-first).
    pub fn recent_session_turns(
        &self,
        repo_path: &Path,
        limit: usize,
    ) -> Result<Vec<SessionTurn>, TsugiError> {
        let norm_path = normalize_repo_path(repo_path);
        self.ledger.recent_session_turns(&norm_path, limit)
    }

    /// Clear persisted REPL conversation history for `repo_path`.
    pub fn clear_session_turns(&self, repo_path: &Path) -> Result<usize, TsugiError> {
        let norm_path = normalize_repo_path(repo_path);
        self.ledger.clear_session_turns(&norm_path)
    }

    /// Retrieve the latest pending snapshot if available (optionally filtered by repo).
    pub fn get_latest_snapshot(&self, repo_path: Option<&str>) -> Result<Option<SnapshotRecord>, TsugiError> {
        self.ledger.get_latest_snapshot(repo_path)
    }

    /// Retrieve the latest pending snapshot discovering repo root from Path.
    pub fn get_latest_snapshot_for_repo(&self, repo_path: &Path) -> Result<Option<SnapshotRecord>, TsugiError> {
        let norm_path = normalize_repo_path(repo_path);
        self.ledger.get_latest_snapshot(Some(&norm_path))
    }

    /// Prune snapshot refs older than `max_age_days`.
    pub fn cleanup(&self, repo_path: &Path, max_age_days: u32) -> Result<usize, TsugiError> {
        let repo = Repository::open(repo_path).map_err(|e| {
            TsugiError::SnapshotFailed(format!("Failed to open repository: {e}"))
        })?;

        let cutoff = Utc::now() - chrono::Duration::days(max_age_days as i64);
        let old_snapshots = self.ledger.get_snapshots_before(&cutoff.to_rfc3339())?;

        let mut cleaned = 0;
        for snapshot in &old_snapshots {
            if let Ok(refs) = repo.references_glob("refs/tsugi/snapshots/*") {
                for mut reference in refs.flatten() {
                    let matches_id = reference
                        .name()
                        .map(|n| n.contains(&snapshot.id[..8]))
                        .unwrap_or(false);
                    if matches_id {
                        let ref_name = reference.name().unwrap_or("unknown").to_string();
                        if let Err(e) = reference.delete() {
                            warn!("SafetyVault: failed to delete snapshot ref {ref_name}: {e}");
                        } else {
                            cleaned += 1;
                        }
                    }
                }
            }

            self.ledger.mark_rolled_back(&snapshot.id)?;
        }

        if cleaned > 0 {
            info!("SafetyVault: cleaned up {cleaned} old snapshot refs");
        }

        Ok(cleaned)
    }

    /// Access the underlying ledger for tests or low-level migrations.
    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }
}

/// Compute fallback Git author/committer environment overrides using `git config`
/// (matching the `git` CLI's own config resolution rather than `libgit2`, which can
/// disagree with `GIT_CONFIG_GLOBAL`/`GIT_CONFIG_NOSYSTEM` and Windows home vars).
fn snapshot_git_env(repo_path: &Path) -> Vec<(&'static str, &'static str)> {
    let config_out = executor::run_git_args(
        repo_path,
        &["config", "--get-regexp", r"^user\.(name|email)$"],
        10,
    );
    let stdout = match config_out {
        Ok(out) if out.success => out.stdout,
        _ => String::new(),
    };
    fallback_git_env_from_config(&stdout)
}

fn fallback_git_env_from_config(config_stdout: &str) -> Vec<(&'static str, &'static str)> {
    let mut name_val = "";
    let mut email_val = "";
    for line in config_stdout.lines() {
        let Some((key, val)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        if key.eq_ignore_ascii_case("user.name") {
            name_val = val.trim();
        } else if key.eq_ignore_ascii_case("user.email") {
            email_val = val.trim();
        }
    }
    let has_name = !name_val.is_empty();
    let has_email = !email_val.is_empty();

    let mut env = Vec::new();
    if !has_name {
        if std::env::var_os("GIT_AUTHOR_NAME").is_none() {
            env.push(("GIT_AUTHOR_NAME", "tsugi"));
        }
        if std::env::var_os("GIT_COMMITTER_NAME").is_none() {
            env.push(("GIT_COMMITTER_NAME", "tsugi"));
        }
    }
    if !has_email {
        if std::env::var_os("GIT_AUTHOR_EMAIL").is_none() {
            env.push(("GIT_AUTHOR_EMAIL", "tsugi@local"));
        }
        if std::env::var_os("GIT_COMMITTER_EMAIL").is_none() {
            env.push(("GIT_COMMITTER_EMAIL", "tsugi@local"));
        }
    }
    env
}

/// Helper to create a stash commit object using `git stash create` and untracked file capture.
fn create_stash_object(repo_path: &Path, head_sha: &str) -> Result<Option<String>, TsugiError> {
    if head_sha == "unborn" {
        debug!("SafetyVault: unborn repository, no stash possible");
        return Ok(None);
    }

    let snap_env = snapshot_git_env(repo_path);

    // 1. Run git stash create to capture staged and unstaged tracked changes
    let output = executor::run_git_args_with_env(repo_path, &["stash", "create"], &snap_env, None, 60)
        .map_err(|e| {
            TsugiError::SnapshotFailed(format!("Failed to spawn git stash create: {e}"))
        })?;

    // If git stash create fails (e.g. unmerged index entries / active conflicts),
    // fallback to snapshotting the conflicted working tree state directly
    if !output.success {
        debug!("SafetyVault: git stash create returned non-zero, creating conflict working tree snapshot");
        return create_conflict_snapshot_object(repo_path, head_sha);
    }

    let raw_stdout = output.stdout.trim().to_string();
    let tracked_stash_sha = if !raw_stdout.is_empty()
        && raw_stdout.len() == 40
        && raw_stdout.chars().all(|c| c.is_ascii_hexdigit())
    {
        Some(raw_stdout)
    } else {
        None
    };

    // 2. Query untracked files (NUL-delimited via shared helper)
    let untracked_files = list_untracked_files(repo_path)?;

    // If there are no untracked files, return the tracked stash object (or None if working tree clean)
    if untracked_files.is_empty() {
        if let Some(ref sha) = tracked_stash_sha {
            debug!("SafetyVault: created stash object for tracked changes: {sha}");
            return Ok(Some(sha.clone()));
        } else {
            debug!("SafetyVault: working tree clean, no stash needed");
            return Ok(None);
        }
    }

    // 3. Untracked files exist: capture them in an isolated temporary index without touching repo state
    let repo = Repository::discover(repo_path).map_err(|e| {
        TsugiError::SnapshotFailed(format!("Failed to discover repository for untracked snapshot: {e}"))
    })?;
    let git_dir = repo.path();
    let tmp_index_path = git_dir.join(format!("tsugi_untracked_{}.idx", uuid::Uuid::new_v4().simple()));
    let tmp_index_str = tmp_index_path.to_string_lossy().into_owned();
    let idx_env = [("GIT_INDEX_FILE", tmp_index_str.as_str())];

    let mut stdin_payload = Vec::new();
    for file in &untracked_files {
        stdin_payload.extend_from_slice(file.as_bytes());
        stdin_payload.push(0);
    }

    let update_res = executor::run_git_args_with_env(
        repo_path,
        &["update-index", "--add", "-z", "--stdin"],
        &idx_env,
        Some(&stdin_payload),
        60,
    )
    .map_err(|e| {
        let _ = std::fs::remove_file(&tmp_index_path);
        TsugiError::SnapshotFailed(format!("Failed to run git update-index for untracked files: {e}"))
    })?;

    if !update_res.success {
        let _ = std::fs::remove_file(&tmp_index_path);
        return Err(TsugiError::SnapshotFailed(format!(
            "Failed to index untracked files: {}",
            update_res.stderr
        )));
    }

    // Write tree for untracked files
    let write_tree_output =
        executor::run_git_args_with_env(repo_path, &["write-tree"], &idx_env, None, 60).map_err(
            |e| {
                let _ = std::fs::remove_file(&tmp_index_path);
                TsugiError::SnapshotFailed(format!("Failed to write tree for untracked files: {e}"))
            },
        )?;

    let _ = std::fs::remove_file(&tmp_index_path);

    if !write_tree_output.success {
        return Err(TsugiError::SnapshotFailed(format!(
            "git write-tree for untracked files failed: {}",
            write_tree_output.stderr
        )));
    }

    let u_tree = write_tree_output.stdout.trim().to_string();

    // Commit tree for untracked files
    let u_commit_output = executor::run_git_args_with_env(
        repo_path,
        &["commit-tree", "-m", "untracked files on tsugi snapshot", &u_tree],
        &snap_env,
        None,
        60,
    )
    .map_err(|e| {
        TsugiError::SnapshotFailed(format!("Failed to commit tree for untracked files: {e}"))
    })?;

    if !u_commit_output.success {
        return Err(TsugiError::SnapshotFailed(format!(
            "git commit-tree for untracked files failed: {}",
            u_commit_output.stderr
        )));
    }

    let u_commit = u_commit_output.stdout.trim().to_string();

    // 4. Assemble standard 3-parent stash commit object:
    // Parent 1: HEAD
    // Parent 2: Index commit
    // Parent 3: Untracked commit
    let (tree_sha, p1, p2) = if let Some(ref t_sha) = tracked_stash_sha {
        let tree = rev_parse(repo_path, &format!("{t_sha}^{{tree}}"))?;
        let p1 = rev_parse(repo_path, &format!("{t_sha}^1"))?;
        let p2 = rev_parse(repo_path, &format!("{t_sha}^2"))?;
        (tree, p1, p2)
    } else {
        let head_commit = rev_parse(repo_path, "HEAD")?;
        let head_tree = rev_parse(repo_path, "HEAD^{tree}")?;
        let i_commit_output = executor::run_git_args_with_env(
            repo_path,
            &["commit-tree", "-m", "index on tsugi snapshot", "-p", &head_commit, &head_tree],
            &snap_env,
            None,
            60,
        )
        .map_err(|e| TsugiError::SnapshotFailed(format!("Failed to create index commit: {e}")))?;
        if !i_commit_output.success {
            return Err(TsugiError::SnapshotFailed(format!(
                "git commit-tree for index snapshot failed: {}",
                i_commit_output.stderr
            )));
        }
        let i_commit = i_commit_output.stdout.trim().to_string();
        (head_tree, head_commit, i_commit)
    };

    let stash_commit_output = executor::run_git_args_with_env(
        repo_path,
        &[
            "commit-tree",
            "-m",
            "WIP on tsugi snapshot (with untracked files)",
            "-p",
            &p1,
            "-p",
            &p2,
            "-p",
            &u_commit,
            &tree_sha,
        ],
        &snap_env,
        None,
        60,
    )
    .map_err(|e| TsugiError::SnapshotFailed(format!("Failed to create 3-parent stash commit: {e}")))?;

    if !stash_commit_output.success {
        return Err(TsugiError::SnapshotFailed(format!(
            "git commit-tree for stash failed: {}",
            stash_commit_output.stderr
        )));
    }

    let final_stash_sha = stash_commit_output.stdout.trim().to_string();
    debug!("SafetyVault: created 3-parent stash object with untracked files: {final_stash_sha}");
    Ok(Some(final_stash_sha))
}

fn rev_parse(repo_path: &Path, rev: &str) -> Result<String, TsugiError> {
    let output = executor::run_git_args(repo_path, &["rev-parse", rev], 30)
        .map_err(|e| TsugiError::SnapshotFailed(format!("Failed to rev-parse {rev}: {e}")))?;
    if !output.success {
        return Err(TsugiError::SnapshotFailed(format!(
            "git rev-parse {rev} failed: {}",
            output.stderr.trim()
        )));
    }
    Ok(output.stdout.trim().to_string())
}

/// Helper to create a conflict working-tree snapshot when unmerged index entries prevent `git stash create`.
fn create_conflict_snapshot_object(repo_path: &Path, head_sha: &str) -> Result<Option<String>, TsugiError> {
    let repo = Repository::discover(repo_path).map_err(|e| {
        TsugiError::SnapshotFailed(format!("Failed to discover repository for conflict snapshot: {e}"))
    })?;
    let git_dir = repo.path();
    let tmp_index_path = git_dir.join(format!("tsugi_conflict_{}.idx", uuid::Uuid::new_v4().simple()));
    let tmp_index_str = tmp_index_path.to_string_lossy().into_owned();
    let idx_env = [("GIT_INDEX_FILE", tmp_index_str.as_str())];
    let snap_env = snapshot_git_env(repo_path);

    // Populate temporary index with current working tree state (including conflict markers)
    let add_output =
        executor::run_git_args_with_env(repo_path, &["add", "-A"], &idx_env, None, 60).map_err(
            |e| {
                let _ = std::fs::remove_file(&tmp_index_path);
                TsugiError::SnapshotFailed(format!("Failed to add files for conflict snapshot: {e}"))
            },
        )?;

    if !add_output.success {
        let _ = std::fs::remove_file(&tmp_index_path);
        return Err(TsugiError::SnapshotFailed(format!(
            "git add -A for conflict snapshot failed: {}",
            add_output.stderr
        )));
    }

    // Write tree for the temporary conflict index
    let write_tree_output =
        executor::run_git_args_with_env(repo_path, &["write-tree"], &idx_env, None, 60).map_err(
            |e| {
                let _ = std::fs::remove_file(&tmp_index_path);
                TsugiError::SnapshotFailed(format!(
                    "Failed to write tree for conflict snapshot: {e}"
                ))
            },
        )?;

    let _ = std::fs::remove_file(&tmp_index_path);

    if !write_tree_output.success {
        return Err(TsugiError::SnapshotFailed(format!(
            "git write-tree for conflict snapshot failed: {}",
            write_tree_output.stderr
        )));
    }

    let tree_sha = write_tree_output.stdout.trim().to_string();

    // If working tree matches HEAD tree, no snapshot is needed
    if let Ok(head_tree) = rev_parse(repo_path, "HEAD^{tree}")
        && head_tree == tree_sha {
            debug!("SafetyVault: conflict snapshot tree matches HEAD, no snapshot needed");
            return Ok(None);
        }

    // Create a commit object for the conflict state pointing to HEAD
    let commit_output = executor::run_git_args_with_env(
        repo_path,
        &[
            "commit-tree",
            "-m",
            "tsugi snapshot: unmerged conflict working tree",
            "-p",
            head_sha,
            &tree_sha,
        ],
        &snap_env,
        None,
        60,
    )
    .map_err(|e| TsugiError::SnapshotFailed(format!("Failed to commit conflict snapshot: {e}")))?;

    if !commit_output.success {
        return Err(TsugiError::SnapshotFailed(format!(
            "git commit-tree for conflict snapshot failed: {}",
            commit_output.stderr
        )));
    }

    let commit_sha = commit_output.stdout.trim().to_string();
    info!("SafetyVault: created conflict working tree snapshot commit: {commit_sha}");
    Ok(Some(commit_sha))
}

/// Capture all unmerged `:1:` / `:2:` / `:3:` index entries via libgit2.
fn capture_unmerged_index_entries(repo: &Repository) -> Result<Vec<UnmergedIndexEntry>, TsugiError> {
    let index = repo.index().map_err(|e| {
        TsugiError::SnapshotFailed(format!("Failed to open git index for conflict capture: {e}"))
    })?;
    if !index.has_conflicts() {
        return Ok(Vec::new());
    }

    let conflicts = index.conflicts().map_err(|e| {
        TsugiError::SnapshotFailed(format!("Failed to iterate index conflicts: {e}"))
    })?;

    let mut entries = Vec::new();
    for conflict_res in conflicts {
        let conflict = conflict_res.map_err(|e| {
            TsugiError::SnapshotFailed(format!("Failed reading index conflict entry: {e}"))
        })?;
        for (stage, maybe_entry) in [
            (1u8, conflict.ancestor),
            (2u8, conflict.our),
            (3u8, conflict.their),
        ] {
            if let Some(entry) = maybe_entry {
                entries.push(UnmergedIndexEntry {
                    mode: entry.mode,
                    oid: entry.id.to_string(),
                    stage,
                    path: String::from_utf8_lossy(&entry.path).replace('\\', "/"),
                });
            }
        }
    }

    Ok(entries)
}

/// List untracked non-ignored files relative to `repo_path` with `/` separators.
fn list_untracked_files(repo_path: &Path) -> Result<Vec<String>, TsugiError> {
    let raw = executor::run_git_args_raw(
        repo_path,
        &["ls-files", "--others", "--exclude-standard", "-z"],
        &[],
        None,
        30,
    )
    .map_err(|e| TsugiError::SnapshotFailed(format!("Failed to run git ls-files --others: {e}")))?;

    if raw.timed_out || !raw.status.is_some_and(|s| s.success()) {
        let stderr = String::from_utf8_lossy(&raw.stderr).trim().to_string();
        return Err(TsugiError::SnapshotFailed(format!(
            "git ls-files --others failed: {stderr}"
        )));
    }

    let mut files = Vec::new();
    for chunk in raw.stdout.split(|&b| b == 0) {
        if chunk.is_empty() {
            continue;
        }
        let rel = String::from_utf8_lossy(chunk).replace('\\', "/");
        if !rel.is_empty() {
            files.push(rel);
        }
    }
    Ok(files)
}

/// Capture ongoing-operation files in `.git/` (`MERGE_HEAD`, `rebase-merge/*`, etc.).
fn capture_ongoing_op_files(git_dir: &Path) -> Result<Vec<OngoingOpFileEntry>, TsugiError> {
    let mut captured = Vec::new();

    for name in [
        "MERGE_HEAD",
        "MERGE_MSG",
        "MERGE_MODE",
        "SQUASH_MSG",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
    ] {
        let p = git_dir.join(name);
        if p.is_file() {
            let content = std::fs::read(&p).map_err(|e| {
                TsugiError::SnapshotFailed(format!("Failed to read {}: {e}", p.display()))
            })?;
            captured.push(OngoingOpFileEntry {
                rel_git_path: name.to_string(),
                content,
            });
        }
    }

    for dir_name in ["rebase-merge", "rebase-apply"] {
        let dir_path = git_dir.join(dir_name);
        if dir_path.is_dir() {
            collect_dir_files_recursive(git_dir, &dir_path, &mut captured)?;
        }
    }

    Ok(captured)
}

fn collect_dir_files_recursive(
    git_dir: &Path,
    current_dir: &Path,
    out: &mut Vec<OngoingOpFileEntry>,
) -> Result<(), TsugiError> {
    let entries = std::fs::read_dir(current_dir).map_err(|e| {
        TsugiError::SnapshotFailed(format!(
            "Failed to read directory {}: {e}",
            current_dir.display()
        ))
    })?;
    for entry_res in entries {
        let entry = entry_res.map_err(|e| {
            TsugiError::SnapshotFailed(format!("Failed reading dir entry: {e}"))
        })?;
        let path = entry.path();
        if path.is_dir() {
            collect_dir_files_recursive(git_dir, &path, out)?;
        } else if path.is_file() {
            let rel = path
                .strip_prefix(git_dir)
                .map_err(|e| {
                    TsugiError::SnapshotFailed(format!(
                        "Failed computing relative git path for {}: {e}",
                        path.display()
                    ))
                })?
                .to_string_lossy()
                .replace('\\', "/");
            let content = std::fs::read(&path).map_err(|e| {
                TsugiError::SnapshotFailed(format!("Failed to read {}: {e}", path.display()))
            })?;
            out.push(OngoingOpFileEntry {
                rel_git_path: rel,
                content,
            });
        }
    }
    Ok(())
}

/// Clear stage-0 entries for affected paths and restore unmerged `:1:/:2:/:3:` entries.
fn restore_unmerged_index_entries(
    repo_path: &Path,
    entries: &[UnmergedIndexEntry],
    unstage_paths: &[String],
) -> Result<(), TsugiError> {
    let mut clear_paths = BTreeSet::new();
    for p in unstage_paths {
        clear_paths.insert(p.replace('\\', "/"));
    }
    for e in entries {
        clear_paths.insert(e.path.replace('\\', "/"));
    }

    if clear_paths.is_empty() && entries.is_empty() {
        return Ok(());
    }

    let mut payload = String::new();
    for path in &clear_paths {
        payload.push_str(&format!(
            "0 0000000000000000000000000000000000000000\t{path}\n"
        ));
    }
    for entry in entries {
        let norm_path = entry.path.replace('\\', "/");
        payload.push_str(&format!(
            "{:o} {} {}\t{}\n",
            entry.mode, entry.oid, entry.stage, norm_path
        ));
    }

    let out = executor::run_git_args_with_env(
        repo_path,
        &["update-index", "--index-info"],
        &[],
        Some(payload.as_bytes()),
        60,
    )
    .map_err(|e| TsugiError::ExecutionFailed {
        cmd: "git update-index --index-info".to_string(),
        reason: e.to_string(),
    })?;

    if !out.success {
        return Err(TsugiError::ExecutionFailed {
            cmd: "git update-index --index-info".to_string(),
            reason: out.stderr.trim().to_string(),
        });
    }

    Ok(())
}

/// Remove untracked files created after snapshot time (preserving `pre_existing_untracked`).
fn delete_post_snapshot_untracked(
    repo_path: &Path,
    pre_existing_untracked: &[String],
) -> Result<(), TsugiError> {
    let pre_set: BTreeSet<String> = pre_existing_untracked
        .iter()
        .map(|s| s.replace('\\', "/"))
        .collect();
    let current = list_untracked_files(repo_path)?;

    for rel in current {
        let norm = rel.replace('\\', "/");
        if pre_set.contains(&norm) {
            continue;
        }
        let mut full = repo_path.to_path_buf();
        let mut safe = true;
        for comp in norm.split('/') {
            if comp.is_empty() || comp == "." || comp == ".." {
                safe = false;
                break;
            }
            full.push(comp);
        }
        if !safe {
            continue;
        }
        if full.is_file() || std::fs::symlink_metadata(&full).is_ok() {
            let _ = std::fs::remove_file(&full);
            let mut parent = full.parent();
            while let Some(dir) = parent {
                if dir == repo_path {
                    break;
                }
                if std::fs::remove_dir(dir).is_err() {
                    break;
                }
                parent = dir.parent();
            }
        }
    }

    Ok(())
}

/// Recreate `.git/` ongoing-op state files captured at checkpoint time.
fn restore_ongoing_op_files(
    git_dir: &Path,
    files: &[OngoingOpFileEntry],
) -> Result<(), TsugiError> {
    for file in files {
        let rel = Path::new(&file.rel_git_path);
        let is_safe = !rel.is_absolute()
            && rel
                .components()
                .all(|c| matches!(c, Component::Normal(_)));
        if !is_safe {
            return Err(TsugiError::SnapshotFailed(format!(
                "Unsafe ongoing-op relative path '{}'",
                file.rel_git_path
            )));
        }

        let target = git_dir.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                TsugiError::SnapshotFailed(format!(
                    "Failed to create directory {}: {e}",
                    parent.display()
                ))
            })?;
        }
        std::fs::write(&target, &file.content).map_err(|e| {
            TsugiError::SnapshotFailed(format!(
                "Failed to restore {}: {e}",
                target.display()
            ))
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use crate::types::{ExecutionStep, PlanSource, RiskTier};
    use tempfile::TempDir;

    fn test_plan() -> ResolutionPlan {
        ResolutionPlan {
            root_cause: "Test fix".to_string(),
            risk_tier: RiskTier::MutatingSafe,
            execution_steps: vec![ExecutionStep {
                cmd: "git status".to_string(),
                explanation: "Check status".to_string(),
                requires_confirmation: false,
            }],
            rollback_cmd: "git status".to_string(),
            source: PlanSource::Tier0,
            confidence: 1.0,
        }
    }

    #[test]
    fn test_safety_vault_checkpoint_and_rollback() {
        let tmp = TempDir::new().unwrap();
        let repo = Repository::init(tmp.path()).unwrap();

        // Create an initial commit
        let test_file = tmp.path().join("file.txt");
        std::fs::write(&test_file, "initial").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("file.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Initial commit", &tree, &[])
            .unwrap();

        // Initialize vault with a temp sqlite db
        let db_path = tmp.path().join("vault.sqlite");
        let vault = SafetyVault::open(&db_path).unwrap();

        // Mutate working tree
        std::fs::write(&test_file, "dirty state").unwrap();

        // Create checkpoint
        let plan = test_plan();
        let snapshot = vault.checkpoint(tmp.path(), &plan).unwrap();
        assert_eq!(snapshot.plan_summary, "Test fix");
        assert!(!snapshot.rolled_back);
        assert!(snapshot.stash_sha.is_some());

        // Make another commit
        std::fs::write(&test_file, "committed change").unwrap();
        index.add_path(Path::new("file.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let parent = repo.head().unwrap().peel_to_commit().unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Second commit", &tree, &[&parent])
            .unwrap();

        // Verify latest snapshot is found
        let latest = vault.get_latest_snapshot(None).unwrap();
        assert!(latest.is_some());

        // Roll back latest
        let restored = vault.rollback_latest(tmp.path()).unwrap();
        assert!(restored.is_some());

        // Verify snapshot is now marked rolled back
        let after_rollback = vault.get_latest_snapshot(None).unwrap();
        assert!(after_rollback.is_none());
    }

    #[test]
    fn test_safety_vault_pins_head_ref_on_clean_tree() {
        let tmp = TempDir::new().unwrap();
        let repo = Repository::init(tmp.path()).unwrap();

        // Create an initial commit
        let test_file = tmp.path().join("file.txt");
        std::fs::write(&test_file, "initial").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("file.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();
        let head_commit = repo.commit(Some("HEAD"), &sig, &sig, "Initial commit", &tree, &[])
            .unwrap();

        // Working tree is completely clean
        let db_tmp = TempDir::new().unwrap();
        let db_path = db_tmp.path().join("vault.sqlite");
        let vault = SafetyVault::open(&db_path).unwrap();
        let plan = test_plan();
        let snapshot = vault.checkpoint(tmp.path(), &plan).unwrap();
        assert!(snapshot.stash_sha.is_none()); // clean tree

        // Verify head ref was pinned under refs/tsugi/snapshots/*_head
        let head_refs: Vec<String> = repo.references_glob("refs/tsugi/snapshots/*_head")
            .unwrap()
            .flatten()
            .map(|r| r.name().unwrap().to_string())
            .collect();
        assert_eq!(head_refs.len(), 1);

        let pinned_target = repo.find_reference(&head_refs[0]).unwrap().target().unwrap();
        assert_eq!(pinned_target, head_commit);
    }

    #[test]
    fn test_safety_vault_cross_repo_rollback_isolation() {
        let tmp = TempDir::new().unwrap();
        let repo_a_path = tmp.path().join("repo_a");
        let repo_b_path = tmp.path().join("repo_b");
        std::fs::create_dir_all(&repo_a_path).unwrap();
        std::fs::create_dir_all(&repo_b_path).unwrap();

        let repo_a = Repository::init(&repo_a_path).unwrap();
        let _repo_b = Repository::init(&repo_b_path).unwrap();

        // Create commit in repo_a
        let file_a = repo_a_path.join("a.txt");
        std::fs::write(&file_a, "initial a").unwrap();
        let mut idx_a = repo_a.index().unwrap();
        idx_a.add_path(Path::new("a.txt")).unwrap();
        idx_a.write().unwrap();
        let tree_id_a = idx_a.write_tree().unwrap();
        let tree_a = repo_a.find_tree(tree_id_a).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();
        repo_a.commit(Some("HEAD"), &sig, &sig, "A commit", &tree_a, &[]).unwrap();

        let db_path = tmp.path().join("shared_vault.sqlite");
        let vault = SafetyVault::open(&db_path).unwrap();

        // Checkpoint in repo A
        let plan = test_plan();
        let snapshot_a = vault.checkpoint(&repo_a_path, &plan).unwrap();
        assert_eq!(snapshot_a.repo_path, normalize_repo_path(&repo_a_path));

        // Attempting to rollback repo B should return None (not touch repo A's snapshot)
        let rollback_b = vault.rollback_latest(&repo_b_path).unwrap();
        assert!(rollback_b.is_none());

        // Rollback repo A succeeds
        let rollback_a = vault.rollback_latest(&repo_a_path).unwrap();
        assert!(rollback_a.is_some());
        assert_eq!(rollback_a.unwrap().id, snapshot_a.id);
    }

    #[test]
    fn test_safety_vault_record_and_recent_operations() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("vault.sqlite");
        let vault = SafetyVault::open(&db_path).unwrap();
        let plan = test_plan();

        vault
            .record_execution(
                "/tmp/test_repo",
                "fix merge",
                &plan,
                &["git merge --continue".to_string()],
                true,
                None,
            )
            .unwrap();

        let ops = vault.recent_operations(Some("/tmp/test_repo"), 10).unwrap();
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].user_intent, "fix merge");
        assert!(ops[0].success);
    }

    #[test]
    fn test_safety_vault_captures_untracked_files_and_restores() {
        let tmp = TempDir::new().unwrap();
        let repo = Repository::init(tmp.path()).unwrap();

        // Initial commit so we have a HEAD
        let test_file = tmp.path().join("tracked.txt");
        std::fs::write(&test_file, "initial").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("tracked.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Initial commit", &tree, &[]).unwrap();

        // Create an untracked file
        let untracked_file = tmp.path().join("untracked.txt");
        std::fs::write(&untracked_file, "untracked secret data").unwrap();

        let db_path = tmp.path().join("vault.sqlite");
        let vault = SafetyVault::open(&db_path).unwrap();
        let plan = test_plan();

        // Checkpoint captures untracked files into 3-parent stash commit
        let snapshot = vault.checkpoint(tmp.path(), &plan).unwrap();
        assert!(snapshot.stash_sha.is_some());

        // Simulate destructive operation: delete the untracked file and modify tracked file
        std::fs::remove_file(&untracked_file).unwrap();
        std::fs::write(&test_file, "corrupted tracked data").unwrap();
        assert!(!untracked_file.exists());

        // Roll back
        let rolled_back = vault.rollback_latest(tmp.path()).unwrap();
        assert!(rolled_back.is_some());

        // Verify untracked file was restored
        assert!(untracked_file.exists());
        let content = std::fs::read_to_string(&untracked_file).unwrap();
        assert_eq!(content, "untracked secret data");
    }

    #[test]
    fn test_safety_vault_snapshots_and_restores_unmerged_conflict_state() {
        let tmp = TempDir::new().unwrap();
        let repo = Repository::init(tmp.path()).unwrap();
        let file_path = tmp.path().join("conflict.txt");
        std::fs::write(&file_path, "base\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("conflict.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();
        let base_commit = repo.commit(Some("HEAD"), &sig, &sig, "Base commit", &tree, &[]).unwrap();

        // Create branch b1
        let base_obj = repo.find_object(base_commit, None).unwrap();
        let _ = repo.branch("b1", base_obj.as_commit().unwrap(), false).unwrap();

        // Commit on master
        std::fs::write(&file_path, "master change\n").unwrap();
        index.add_path(Path::new("conflict.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let master_parent = repo.head().unwrap().peel_to_commit().unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Master change", &tree, &[&master_parent]).unwrap();

        // Switch to b1 and commit conflicting change
        repo.set_head("refs/heads/b1").unwrap();
        repo.checkout_head(Some(git2::build::CheckoutBuilder::new().force())).unwrap();
        std::fs::write(&file_path, "branch change\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("conflict.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let b1_parent = repo.head().unwrap().peel_to_commit().unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "B1 change", &tree, &[&b1_parent]).unwrap();

        // Switch back to master
        repo.set_head("refs/heads/master").unwrap();
        repo.checkout_head(Some(git2::build::CheckoutBuilder::new().force())).unwrap();

        // Merge b1 into master to create conflict
        let b1_annotated = repo.find_annotated_commit(repo.resolve_reference_from_short_name("b1").unwrap().target().unwrap()).unwrap();
        repo.merge(&[&b1_annotated], None, None).unwrap();
        assert!(repo.index().unwrap().has_conflicts());

        // Checkpoint MUST succeed now, snapshotting the active conflict state!
        let db_path = tmp.path().join("vault.sqlite");
        let vault = SafetyVault::open(&db_path).unwrap();
        let plan = test_plan();
        let snapshot = vault.checkpoint(tmp.path(), &plan).expect("Checkpoint should succeed on unmerged conflict state");
        assert!(snapshot.stash_sha.is_some());

        // Read original conflict text containing markers
        let original_conflict_content = std::fs::read_to_string(&file_path).unwrap();
        assert!(original_conflict_content.contains("<<<<<<<"));

        // Simulate file modification or accidental corruption
        std::fs::write(&file_path, "corrupted conflict resolution\n").unwrap();

        // Roll back
        let rolled_back = vault.rollback_latest(tmp.path()).unwrap();
        assert!(rolled_back.is_some());

        // Verify conflict state was restored accurately
        let restored_content = std::fs::read_to_string(&file_path).unwrap();
        assert_eq!(restored_content, original_conflict_content);
    }

    #[test]
    fn test_safety_vault_restores_original_branch_after_branch_switch() {
        let tmp = TempDir::new().unwrap();
        let repo = Repository::init(tmp.path()).unwrap();
        let file_path = tmp.path().join("app.txt");
        std::fs::write(&file_path, "v1\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("app.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();
        let first_commit = repo.commit(Some("HEAD"), &sig, &sig, "Initial", &tree, &[]).unwrap();

        let original_branch = repo.head().unwrap().shorthand().unwrap().to_string();

        let db_path = tmp.path().join("vault.sqlite");
        let vault = SafetyVault::open(&db_path).unwrap();
        let plan = test_plan();
        let snapshot = vault.checkpoint(tmp.path(), &plan).unwrap();
        assert!(snapshot.head_symbolic_ref.is_some());

        // Simulate plan switching to a new branch and committing
        let out = Command::new("git")
            .args(["switch", "-c", "feature/temp-switch"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        assert!(out.status.success());
        std::fs::write(&file_path, "v2\n").unwrap();
        Command::new("git").args(["add", "app.txt"]).current_dir(tmp.path()).output().unwrap();
        Command::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "v2"])
            .current_dir(tmp.path())
            .output()
            .unwrap();

        // Roll back: must switch back to original_branch at first_commit
        vault.rollback_latest(tmp.path()).unwrap();
        let head = repo.head().unwrap();
        assert_eq!(head.shorthand().unwrap(), original_branch);
        assert_eq!(head.target().unwrap(), first_commit);
    }

    #[test]
    fn test_safety_vault_restores_all_branch_tips_after_switch_and_merge() {
        let tmp = TempDir::new().unwrap();
        let repo = Repository::init(tmp.path()).unwrap();
        let file_path = tmp.path().join("app.txt");
        std::fs::write(&file_path, "v1\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("app.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();
        let main_commit = repo.commit(Some("HEAD"), &sig, &sig, "Initial", &tree, &[]).unwrap();

        let main_branch_name = repo.head().unwrap().shorthand().unwrap().to_string();
        let main_ref = format!("refs/heads/{main_branch_name}");

        // Create and switch to `develop`, then add a commit ahead of main
        assert!(
            Command::new("git")
                .args(["switch", "-c", "develop"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        std::fs::write(&file_path, "v2 from develop\n").unwrap();
        Command::new("git").args(["add", "app.txt"]).current_dir(tmp.path()).output().unwrap();
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "develop commit"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        let develop_commit = repo.head().unwrap().target().unwrap();
        assert_ne!(develop_commit, main_commit);

        let db_path = tmp.path().join("vault.sqlite");
        let vault = SafetyVault::open(&db_path).unwrap();
        let plan = test_plan();
        let snapshot = vault.checkpoint(tmp.path(), &plan).unwrap();
        assert!(!snapshot.branch_refs.is_empty());

        // Execute multi-branch merge onto main
        assert!(
            Command::new("git")
                .args(["switch", &main_branch_name])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "merge", "develop"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        assert_eq!(repo.find_reference(&main_ref).unwrap().target().unwrap(), develop_commit);

        // Undo must restore HEAD -> develop AND restore main -> main_commit
        vault.rollback_latest(tmp.path()).unwrap();
        let head = repo.head().unwrap();
        assert_eq!(head.shorthand().unwrap(), "develop");
        assert_eq!(head.target().unwrap(), develop_commit);
        assert_eq!(repo.find_reference(&main_ref).unwrap().target().unwrap(), main_commit);
    }

    #[test]
    fn test_safety_vault_restores_merge_head_unmerged_stages_modes_both_added_and_deletes_untracked() {
        let tmp = TempDir::new().unwrap();
        let repo = Repository::init(tmp.path()).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();

        // 1. Initial commit with `script.sh` (executable 100755)
        let script_path = tmp.path().join("script.sh");
        std::fs::write(&script_path, "#!/bin/sh\necho base\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("script.sh")).unwrap();
        index.write().unwrap();
        // Force 100755 mode via git update-index --chmod=+x so it works identically on Windows & Unix
        assert!(
            Command::new("git")
                .args(["update-index", "--chmod=+x", "script.sh"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        // On Unix (core.filemode=true), also set the working-tree exec bit so the
        // subsequent `git add script.sh` on `ours` does not reset stage 2 back to 100644.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&script_path, perms).unwrap();
        }
        let mut index = repo.index().unwrap();
        index.read(true).unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let base_oid = repo
            .commit(Some("HEAD"), &sig, &sig, "Base commit", &tree, &[])
            .unwrap();
        let default_branch = repo.head().unwrap().shorthand().unwrap().to_string();

        // Branch `feature` from base
        let base_commit = repo.find_commit(base_oid).unwrap();
        repo.branch("feature", &base_commit, false).unwrap();

        // On default branch: modify `script.sh` AND add `both_added.txt`
        std::fs::write(&script_path, "#!/bin/sh\necho ours\n").unwrap();
        let both_added_path = tmp.path().join("both_added.txt");
        std::fs::write(&both_added_path, "ours added\n").unwrap();
        assert!(
            Command::new("git")
                .args(["add", "script.sh", "both_added.txt"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "ours"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );

        // On `feature`: modify `script.sh` AND add `both_added.txt`
        assert!(
            Command::new("git")
                .args(["checkout", "feature"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        std::fs::write(&script_path, "#!/bin/sh\necho theirs\n").unwrap();
        std::fs::write(&both_added_path, "theirs added\n").unwrap();
        assert!(
            Command::new("git")
                .args(["add", "script.sh", "both_added.txt"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "theirs"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );

        // Switch back and run `git merge feature` to produce real MERGE_HEAD + BothModified + BothAdded
        assert!(
            Command::new("git")
                .args(["checkout", &default_branch])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        let merge_out = Command::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "merge", "feature"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        assert!(!merge_out.status.success(), "Merge should stop with conflicts");
        assert_eq!(repo.state(), git2::RepositoryState::Merge);
        assert!(repo.path().join("MERGE_HEAD").exists());

        // Pre-existing untracked file before checkpoint must survive rollback
        let pre_untracked = tmp.path().join("keep_me.txt");
        std::fs::write(&pre_untracked, "keep\n").unwrap();

        let original_script = std::fs::read_to_string(&script_path).unwrap();
        let original_both_added = std::fs::read_to_string(&both_added_path).unwrap();
        assert!(original_script.contains("<<<<<<<"));
        assert!(original_both_added.contains("<<<<<<<"));

        // Checkpoint
        let db_tmp = TempDir::new().unwrap();
        let vault = SafetyVault::open(&db_tmp.path().join("vault.sqlite")).unwrap();
        let snapshot = vault.checkpoint(tmp.path(), &test_plan()).unwrap();
        assert!(snapshot.had_ongoing_op);

        // Simulate batch merge + repair: overwrite conflicts, stage them, and create repair-only untracked file
        std::fs::write(&script_path, "#!/bin/sh\necho resolved\n").unwrap();
        std::fs::write(&both_added_path, "resolved both\n").unwrap();
        let repair_new = tmp.path().join("src").join("repair_created.rs");
        std::fs::create_dir_all(repair_new.parent().unwrap()).unwrap();
        std::fs::write(&repair_new, "pub fn temp() {}\n").unwrap();
        assert!(
            Command::new("git")
                .args(["add", "script.sh", "both_added.txt"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(!repo.index().unwrap().has_conflicts());

        // Roll back snapshot
        vault.rollback_snapshot(tmp.path(), &snapshot).unwrap();

        // 1. Repository state & .git/MERGE_HEAD restored
        let repo_after = Repository::open(tmp.path()).unwrap();
        assert_eq!(repo_after.state(), git2::RepositoryState::Merge);
        assert!(repo_after.path().join("MERGE_HEAD").exists());

        // 2. Working tree conflict markers restored
        assert_eq!(std::fs::read_to_string(&script_path).unwrap(), original_script);
        assert_eq!(std::fs::read_to_string(&both_added_path).unwrap(), original_both_added);

        // 3. Pre-existing untracked file preserved; repair-created untracked file & empty parent dir deleted
        assert!(pre_untracked.exists());
        assert!(!repair_new.exists());
        assert!(!tmp.path().join("src").exists());

        // 4. Unmerged index stages (:1:/:2:/:3:) and 100755 mode restored; BothAdded has no stage 0
        let idx_after = repo_after.index().unwrap();
        assert!(idx_after.has_conflicts());
        let mut script_stages = Vec::new();
        let mut both_added_stages = Vec::new();
        for c in idx_after.conflicts().unwrap().flatten() {
            if let Some(e) = c.ancestor {
                let p = String::from_utf8_lossy(&e.path).to_string();
                if p == "script.sh" {
                    script_stages.push((1, e.mode));
                } else if p == "both_added.txt" {
                    both_added_stages.push((1, e.mode));
                }
            }
            if let Some(e) = c.our {
                let p = String::from_utf8_lossy(&e.path).to_string();
                if p == "script.sh" {
                    script_stages.push((2, e.mode));
                } else if p == "both_added.txt" {
                    both_added_stages.push((2, e.mode));
                }
            }
            if let Some(e) = c.their {
                let p = String::from_utf8_lossy(&e.path).to_string();
                if p == "script.sh" {
                    script_stages.push((3, e.mode));
                } else if p == "both_added.txt" {
                    both_added_stages.push((3, e.mode));
                }
            }
        }
        assert_eq!(
            script_stages,
            vec![(1, 0o100755), (2, 0o100755), (3, 0o100755)]
        );
        assert_eq!(
            both_added_stages,
            vec![(2, 0o100644), (3, 0o100644)]
        );
        // Ensure stage 0 does NOT exist for both_added.txt
        assert!(idx_after.get_path(Path::new("both_added.txt"), 0).is_none());
    }

    #[test]
    fn test_safety_vault_checkpoint_and_rollback_from_subdirectory() {
        let tmp = TempDir::new().unwrap();
        let repo = Repository::init(tmp.path()).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();

        let conflict_file = tmp.path().join("conflict.txt");
        let sub_dir = tmp.path().join("sub");
        std::fs::create_dir_all(&sub_dir).unwrap();
        std::fs::write(&conflict_file, "base\n").unwrap();
        std::fs::write(sub_dir.join("tracked.txt"), "sub base\n").unwrap();

        assert!(
            Command::new("git")
                .args(["add", "."])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "base"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );

        let default_branch = repo.head().unwrap().shorthand().unwrap().to_string();
        {
            let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
            repo.branch("feature", &head_commit, false).unwrap();
        }

        std::fs::write(&conflict_file, "ours\n").unwrap();
        assert!(
            Command::new("git")
                .args(["add", "conflict.txt"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "ours"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );

        assert!(
            Command::new("git")
                .args(["checkout", "feature"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        std::fs::write(&conflict_file, "theirs\n").unwrap();
        assert!(
            Command::new("git")
                .args(["add", "conflict.txt"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "theirs"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );

        assert!(
            Command::new("git")
                .args(["checkout", &default_branch])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        let merge_out = Command::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "merge", "feature"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        assert!(!merge_out.status.success());

        // Pre-existing untracked file inside `sub/`
        let keep_me = sub_dir.join("keep_me.txt");
        std::fs::write(&keep_me, "important untracked in sub\n").unwrap();
        let original_conflict = std::fs::read_to_string(&conflict_file).unwrap();
        assert!(original_conflict.contains("<<<<<<<"));

        let db_tmp = TempDir::new().unwrap();
        let vault = SafetyVault::open(&db_tmp.path().join("vault.sqlite")).unwrap();

        // Invoke checkpoint from `sub/` subdirectory
        let snapshot = vault.checkpoint(&sub_dir, &test_plan()).unwrap();
        assert!(snapshot.had_ongoing_op);

        // Mutate root conflict, stage it, and create post-snapshot untracked file at root
        std::fs::write(&conflict_file, "resolved\n").unwrap();
        assert!(
            Command::new("git")
                .args(["add", "conflict.txt"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        let post_created = tmp.path().join("root_new_dir").join("created.txt");
        std::fs::create_dir_all(post_created.parent().unwrap()).unwrap();
        std::fs::write(&post_created, "should be deleted\n").unwrap();

        // Invoke rollback_snapshot directly from `sub/` subdirectory
        vault.rollback_snapshot(&sub_dir, &snapshot).unwrap();

        // 1. Pre-existing `sub/keep_me.txt` survived
        assert_eq!(
            std::fs::read_to_string(&keep_me)
                .unwrap()
                .replace("\r\n", "\n"),
            "important untracked in sub\n"
        );
        // 2. Root conflict markers, MERGE_HEAD, and unmerged index stages restored
        assert_eq!(
            std::fs::read_to_string(&conflict_file)
                .unwrap()
                .replace("\r\n", "\n"),
            original_conflict.replace("\r\n", "\n")
        );
        let repo_after = Repository::open(tmp.path()).unwrap();
        assert_eq!(repo_after.state(), git2::RepositoryState::Merge);
        assert!(repo_after.path().join("MERGE_HEAD").exists());
        assert!(repo_after.index().unwrap().has_conflicts());
        // 3. Post-snapshot `root_new_dir/created.txt` and empty parent dir deleted
        assert!(!post_created.exists());
        assert!(!tmp.path().join("root_new_dir").exists());
        let _ = sig;
    }

    #[test]
    fn test_fallback_git_env_from_config_handles_missing_and_partial_identity() {
        let missing = fallback_git_env_from_config("");
        let has_key = |env: &[(&str, &str)], k: &str| env.iter().any(|(ek, _)| *ek == k);
        if std::env::var_os("GIT_AUTHOR_NAME").is_none() {
            assert!(has_key(&missing, "GIT_AUTHOR_NAME"));
        }
        if std::env::var_os("GIT_COMMITTER_EMAIL").is_none() {
            assert!(has_key(&missing, "GIT_COMMITTER_EMAIL"));
        }

        let name_only = fallback_git_env_from_config("user.name Alice\n");
        assert!(!has_key(&name_only, "GIT_AUTHOR_NAME"));
        assert!(!has_key(&name_only, "GIT_COMMITTER_NAME"));
        if std::env::var_os("GIT_AUTHOR_EMAIL").is_none() {
            assert!(has_key(&name_only, "GIT_AUTHOR_EMAIL"));
        }

        let overridden_empty =
            fallback_git_env_from_config("user.name Global\nuser.email g@example.com\nuser.email \n");
        assert!(!has_key(&overridden_empty, "GIT_AUTHOR_NAME"));
        if std::env::var_os("GIT_AUTHOR_EMAIL").is_none() {
            assert!(has_key(&overridden_empty, "GIT_AUTHOR_EMAIL"));
        }

        let complete = fallback_git_env_from_config("USER.NAME Alice\nUSER.EMAIL alice@example.com\n");
        assert!(complete.is_empty());
    }

    #[test]
    fn test_safety_vault_checkpoint_succeeds_without_git_identity_config() {
        let tmp = TempDir::new().unwrap();
        let fake_home = TempDir::new().unwrap();
        let repo = Repository::init(tmp.path()).unwrap();
        std::fs::write(tmp.path().join("tracked.txt"), "base\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("tracked.txt")).unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Initial", &tree, &[]).unwrap();

        // Untracked file forces `git commit-tree` during snapshot creation
        std::fs::write(tmp.path().join("untracked.txt"), "hello\n").unwrap();

        // Verify `git config --get-regexp` sees no identity under isolated CI-like env
        let empty_cfg = fake_home.path().join(".gitconfig");
        std::fs::write(&empty_cfg, "").unwrap();
        let cfg_str = empty_cfg.to_string_lossy().into_owned();
        let probe = executor::run_git_args_with_env(
            tmp.path(),
            &["config", "--get-regexp", r"^user\.(name|email)$"],
            &[
                ("GIT_CONFIG_NOSYSTEM", "1"),
                ("GIT_CONFIG_GLOBAL", cfg_str.as_str()),
            ],
            None,
            10,
        )
        .unwrap();
        assert!(!probe.success, "expected empty git identity in isolated env");

        // `commit-tree` with fallback env succeeds even with isolated empty config
        let snap_env = fallback_git_env_from_config(&probe.stdout);
        let mut combined_env = snap_env;
        combined_env.push(("GIT_CONFIG_NOSYSTEM", "1"));
        combined_env.push(("GIT_CONFIG_GLOBAL", cfg_str.as_str()));
        let head_tree = rev_parse(tmp.path(), "HEAD^{tree}").unwrap();
        let commit_out = executor::run_git_args_with_env(
            tmp.path(),
            &["commit-tree", "-m", "tsugi ci check", &head_tree],
            &combined_env,
            None,
            10,
        )
        .unwrap();
        assert!(
            commit_out.success,
            "commit-tree failed under isolated CI env: {}",
            commit_out.stderr
        );
    }
}
