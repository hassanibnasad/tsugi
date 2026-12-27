//! # Local SQLite Audit Ledger
//!
//! Every tsugi operation is recorded in a local SQLite database at
//! `~/.tsugi/ledger.sqlite`. This provides:
//!
//! - **Snapshot history**: Every pre-mutation snapshot is logged for `tsugi undo`.
//! - **Operation audit trail**: Full history of what tsugi has done in each repo.
//! - **DPO flywheel data**: Failed resolutions (detected by `tsugi undo` within
//!   60 seconds) become hard-negative training pairs for the next model version.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use rusqlite::{params, Connection};
use tracing::debug;

use crate::types::{SessionTurn, SnapshotRecord, TsugiError};

/// A single unmerged Git index stage entry (`:1:`, `:2:`, or `:3:`) captured at checkpoint time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnmergedIndexEntry {
    pub mode: u32,
    pub oid: String,
    pub stage: u8,
    pub path: String,
}

/// A `.git/` state file captured during an active merge/rebase/cherry-pick/revert checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OngoingOpFileEntry {
    pub rel_git_path: String,
    pub content: Vec<u8>,
}

/// Extended conflict & working-tree metadata associated with a `SnapshotRecord`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictSnapshotMetadata {
    pub snapshot_id: String,
    pub unmerged_entries: Vec<UnmergedIndexEntry>,
    pub pre_existing_untracked: Vec<String>,
    pub ongoing_op_files: Vec<OngoingOpFileEntry>,
}

/// The local audit ledger backed by SQLite.
pub struct Ledger {
    conn: Connection,
}

impl Ledger {
    /// Open or create the ledger database at the given path.
    pub fn open(path: &Path) -> Result<Self, TsugiError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                TsugiError::LedgerError(format!("Failed to create ledger directory: {e}"))
            })?;
        }

        let conn = Connection::open(path).map_err(|e| {
            TsugiError::LedgerError(format!("Failed to open ledger database: {e}"))
        })?;

        // Enable WAL mode and busy timeout to survive concurrent Git hook / CLI accesses
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000;")
            .ok();

        // Create tables if they don't exist
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS snapshots (
                id TEXT PRIMARY KEY,
                timestamp TEXT NOT NULL,
                head_sha TEXT NOT NULL,
                stash_sha TEXT,
                plan_summary TEXT NOT NULL,
                rolled_back INTEGER NOT NULL DEFAULT 0,
                repo_path TEXT,
                head_symbolic_ref TEXT,
                had_ongoing_op INTEGER NOT NULL DEFAULT 0,
                branch_refs_json TEXT
            );

            CREATE TABLE IF NOT EXISTS operations (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp TEXT NOT NULL,
                repo_path TEXT NOT NULL,
                user_intent TEXT NOT NULL,
                plan_source TEXT NOT NULL,
                risk_tier TEXT NOT NULL,
                commands_executed TEXT NOT NULL,
                success INTEGER NOT NULL,
                undo_triggered INTEGER NOT NULL DEFAULT 0,
                undo_timestamp TEXT,
                snapshot_id TEXT,
                FOREIGN KEY (snapshot_id) REFERENCES snapshots(id)
            );

            CREATE TABLE IF NOT EXISTS snapshot_conflict_metadata (
                snapshot_id TEXT PRIMARY KEY,
                unmerged_entries_json TEXT NOT NULL,
                pre_existing_untracked_json TEXT NOT NULL,
                ongoing_op_files_json TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS session_turns (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp TEXT NOT NULL,
                repo_path TEXT NOT NULL,
                user_prompt TEXT NOT NULL,
                assistant_response TEXT NOT NULL,
                executed INTEGER NOT NULL,
                commands_json TEXT NOT NULL,
                outcome_note TEXT
            );

            CREATE INDEX IF NOT EXISTS idx_snapshots_timestamp ON snapshots(timestamp);
            CREATE INDEX IF NOT EXISTS idx_operations_timestamp ON operations(timestamp);
            CREATE INDEX IF NOT EXISTS idx_operations_repo ON operations(repo_path);
            CREATE INDEX IF NOT EXISTS idx_session_turns_repo ON session_turns(repo_path, id);",
        )
        .map_err(|e| {
            TsugiError::LedgerError(format!("Failed to create ledger tables: {e}"))
        })?;

        // Idempotent schema migrations for pre-existing databases
        let _ = conn.execute("ALTER TABLE snapshots ADD COLUMN repo_path TEXT", []);
        let _ = conn.execute("ALTER TABLE snapshots ADD COLUMN head_symbolic_ref TEXT", []);
        let _ = conn.execute(
            "ALTER TABLE snapshots ADD COLUMN had_ongoing_op INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute("ALTER TABLE snapshots ADD COLUMN branch_refs_json TEXT", []);

        debug!("Ledger opened at: {}", path.display());
        Ok(Self { conn })
    }

    /// Open the ledger at the default location (`~/.tsugi/ledger.sqlite`).
    pub fn open_default() -> Result<Self, TsugiError> {
        let path = default_ledger_path();
        Self::open(&path)
    }

    /// Insert a snapshot record.
    pub fn insert_snapshot(&self, snapshot: &SnapshotRecord) -> Result<(), TsugiError> {
        let branch_refs_json =
            serde_json::to_string(&snapshot.branch_refs).unwrap_or_else(|_| "[]".to_string());
        self.conn
            .execute(
                "INSERT INTO snapshots (id, timestamp, head_sha, stash_sha, plan_summary, rolled_back, repo_path, head_symbolic_ref, had_ongoing_op, branch_refs_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    snapshot.id,
                    snapshot.timestamp,
                    snapshot.head_sha,
                    snapshot.stash_sha,
                    snapshot.plan_summary,
                    snapshot.rolled_back as i32,
                    snapshot.repo_path,
                    snapshot.head_symbolic_ref,
                    snapshot.had_ongoing_op as i32,
                    branch_refs_json,
                ],
            )
            .map_err(|e| TsugiError::LedgerError(format!("Failed to insert snapshot: {e}")))?;

        Ok(())
    }

    /// Mark a snapshot as rolled back and flag linked operations in the audit trail.
    pub fn mark_rolled_back(&self, snapshot_id: &str) -> Result<(), TsugiError> {
        self.conn
            .execute(
                "UPDATE snapshots SET rolled_back = 1 WHERE id = ?1",
                params![snapshot_id],
            )
            .map_err(|e| TsugiError::LedgerError(format!("Failed to mark snapshot: {e}")))?;

        let now = chrono::Utc::now().to_rfc3339();
        self.conn
            .execute(
                "UPDATE operations SET undo_triggered = 1, undo_timestamp = ?2 WHERE snapshot_id = ?1",
                params![snapshot_id, now],
            )
            .map_err(|e| TsugiError::LedgerError(format!("Failed to mark operation undo: {e}")))?;

        Ok(())
    }

    /// Persist conflict/index/ongoing-op metadata for a snapshot.
    pub fn save_conflict_metadata(&self, meta: &ConflictSnapshotMetadata) -> Result<(), TsugiError> {
        let unmerged_json = serde_json::to_string(&meta.unmerged_entries).map_err(|e| {
            TsugiError::LedgerError(format!("Failed to serialize unmerged entries: {e}"))
        })?;
        let untracked_json =
            serde_json::to_string(&meta.pre_existing_untracked).map_err(|e| {
                TsugiError::LedgerError(format!("Failed to serialize untracked paths: {e}"))
            })?;
        let ongoing_json = serde_json::to_string(&meta.ongoing_op_files).map_err(|e| {
            TsugiError::LedgerError(format!("Failed to serialize ongoing-op files: {e}"))
        })?;

        self.conn
            .execute(
                "INSERT OR REPLACE INTO snapshot_conflict_metadata
                 (snapshot_id, unmerged_entries_json, pre_existing_untracked_json, ongoing_op_files_json)
                 VALUES (?1, ?2, ?3, ?4)",
                params![meta.snapshot_id, unmerged_json, untracked_json, ongoing_json],
            )
            .map_err(|e| {
                TsugiError::LedgerError(format!("Failed to save conflict metadata: {e}"))
            })?;

        Ok(())
    }

    /// Load conflict/index/ongoing-op metadata for a snapshot if present.
    pub fn get_conflict_metadata(
        &self,
        snapshot_id: &str,
    ) -> Result<Option<ConflictSnapshotMetadata>, TsugiError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT snapshot_id, unmerged_entries_json, pre_existing_untracked_json, ongoing_op_files_json
                 FROM snapshot_conflict_metadata
                 WHERE snapshot_id = ?1",
            )
            .map_err(|e| {
                TsugiError::LedgerError(format!("Failed to prepare conflict metadata query: {e}"))
            })?;

        let mut rows = stmt
            .query(params![snapshot_id])
            .map_err(|e| TsugiError::LedgerError(format!("Failed to query conflict metadata: {e}")))?;

        let Some(row) = rows.next().map_err(|e| {
            TsugiError::LedgerError(format!("Failed to read conflict metadata row: {e}"))
        })?
        else {
            return Ok(None);
        };

        let snapshot_id: String = row.get(0).map_err(|e| {
            TsugiError::LedgerError(format!("Failed to decode snapshot_id: {e}"))
        })?;
        let unmerged_json: String = row.get(1).map_err(|e| {
            TsugiError::LedgerError(format!("Failed to decode unmerged_entries_json: {e}"))
        })?;
        let untracked_json: String = row.get(2).map_err(|e| {
            TsugiError::LedgerError(format!("Failed to decode pre_existing_untracked_json: {e}"))
        })?;
        let ongoing_json: String = row.get(3).map_err(|e| {
            TsugiError::LedgerError(format!("Failed to decode ongoing_op_files_json: {e}"))
        })?;

        let unmerged_entries: Vec<UnmergedIndexEntry> = serde_json::from_str(&unmerged_json)
            .map_err(|e| {
                TsugiError::LedgerError(format!("Failed to parse unmerged_entries_json: {e}"))
            })?;
        let pre_existing_untracked: Vec<String> = serde_json::from_str(&untracked_json)
            .map_err(|e| {
                TsugiError::LedgerError(format!("Failed to parse pre_existing_untracked_json: {e}"))
            })?;
        let ongoing_op_files: Vec<OngoingOpFileEntry> = serde_json::from_str(&ongoing_json)
            .map_err(|e| {
                TsugiError::LedgerError(format!("Failed to parse ongoing_op_files_json: {e}"))
            })?;

        Ok(Some(ConflictSnapshotMetadata {
            snapshot_id,
            unmerged_entries,
            pre_existing_untracked,
            ongoing_op_files,
        }))
    }

    /// Get the most recent un-reverted snapshot, optionally filtered by repository path (for `tsugi undo`).
    pub fn get_latest_snapshot(&self, repo_path: Option<&str>) -> Result<Option<SnapshotRecord>, TsugiError> {
        let (query, params): (&str, Vec<Box<dyn rusqlite::types::ToSql>>) = if let Some(path) = repo_path {
            (
                "SELECT id, timestamp, repo_path, head_sha, stash_sha, plan_summary, rolled_back, head_symbolic_ref, had_ongoing_op, branch_refs_json
                 FROM snapshots
                 WHERE rolled_back = 0 AND repo_path = ?1
                 ORDER BY timestamp DESC
                 LIMIT 1",
                vec![Box::new(path.to_string())],
            )
        } else {
            (
                "SELECT id, timestamp, repo_path, head_sha, stash_sha, plan_summary, rolled_back, head_symbolic_ref, had_ongoing_op, branch_refs_json
                 FROM snapshots
                 WHERE rolled_back = 0
                 ORDER BY timestamp DESC
                 LIMIT 1",
                vec![],
            )
        };

        let mut stmt = self
            .conn
            .prepare(query)
            .map_err(|e| TsugiError::LedgerError(format!("Failed to query snapshots: {e}")))?;

        let param_refs: Vec<&dyn rusqlite::types::ToSql> = params.iter().map(|p| p.as_ref()).collect();

        let result = stmt
            .query_row(param_refs.as_slice(), Self::row_to_snapshot)
            .ok();

        Ok(result)
    }

    /// Get all snapshots before a given timestamp (for cleanup).
    pub fn get_snapshots_before(&self, before: &str) -> Result<Vec<SnapshotRecord>, TsugiError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, timestamp, repo_path, head_sha, stash_sha, plan_summary, rolled_back, head_symbolic_ref, had_ongoing_op, branch_refs_json
                 FROM snapshots
                 WHERE timestamp < ?1
                 ORDER BY timestamp ASC",
            )
            .map_err(|e| TsugiError::LedgerError(format!("Failed to query snapshots: {e}")))?;

        let results = stmt
            .query_map(params![before], Self::row_to_snapshot)
            .map_err(|e| TsugiError::LedgerError(format!("Failed to iterate snapshots: {e}")))?;

        let mut snapshots = Vec::new();
        for result in results {
            snapshots.push(
                result.map_err(|e| TsugiError::LedgerError(format!("Row read error: {e}")))?,
            );
        }

        Ok(snapshots)
    }

    fn row_to_snapshot(row: &rusqlite::Row<'_>) -> rusqlite::Result<SnapshotRecord> {
        let branch_refs_json = row.get::<_, Option<String>>(9).unwrap_or(None);
        let branch_refs = branch_refs_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<Vec<(String, String)>>(s).ok())
            .unwrap_or_default();
        Ok(SnapshotRecord {
            id: row.get(0)?,
            timestamp: row.get(1)?,
            repo_path: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
            head_sha: row.get(3)?,
            stash_sha: row.get(4)?,
            plan_summary: row.get(5)?,
            rolled_back: row.get::<_, i32>(6)? != 0,
            head_symbolic_ref: row.get::<_, Option<String>>(7).unwrap_or(None),
            had_ongoing_op: row.get::<_, Option<i32>>(8).unwrap_or(None).unwrap_or(0) != 0,
            branch_refs,
        })
    }

    /// Record a completed operation.
    #[allow(clippy::too_many_arguments)]
    pub fn record_operation(
        &self,
        repo_path: &str,
        user_intent: &str,
        plan_source: &str,
        risk_tier: &str,
        commands: &[String],
        success: bool,
        snapshot_id: Option<&str>,
    ) -> Result<(), TsugiError> {
        let commands_json =
            serde_json::to_string(commands).unwrap_or_else(|_| "[]".to_string());

        self.conn
            .execute(
                "INSERT INTO operations (timestamp, repo_path, user_intent, plan_source, risk_tier, commands_executed, success, snapshot_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    chrono::Utc::now().to_rfc3339(),
                    repo_path,
                    user_intent,
                    plan_source,
                    risk_tier,
                    commands_json,
                    success as i32,
                    snapshot_id,
                ],
            )
            .map_err(|e| TsugiError::LedgerError(format!("Failed to record operation: {e}")))?;

        Ok(())
    }

    /// Get the count of operations for a given repository.
    pub fn operation_count(&self, repo_path: &str) -> Result<usize, TsugiError> {
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM operations WHERE repo_path = ?1",
                params![repo_path],
                |row| row.get(0),
            )
            .map_err(|e| TsugiError::LedgerError(format!("Failed to count operations: {e}")))?;

        Ok(count as usize)
    }

    /// Get recent operations for display in `tsugi history`.
    pub fn recent_operations(
        &self,
        repo_path: Option<&str>,
        limit: usize,
    ) -> Result<Vec<OperationRecord>, TsugiError> {
        let (query, param): (&str, Vec<Box<dyn rusqlite::types::ToSql>>) = if let Some(path) = repo_path {
            (
                "SELECT timestamp, repo_path, user_intent, plan_source, risk_tier, commands_executed, success, undo_triggered
                 FROM operations
                 WHERE repo_path = ?1
                 ORDER BY timestamp DESC
                 LIMIT ?2",
                vec![Box::new(path.to_string()), Box::new(limit as i64)],
            )
        } else {
            (
                "SELECT timestamp, repo_path, user_intent, plan_source, risk_tier, commands_executed, success, undo_triggered
                 FROM operations
                 ORDER BY timestamp DESC
                 LIMIT ?1",
                vec![Box::new(limit as i64)],
            )
        };

        let mut stmt = self
            .conn
            .prepare(query)
            .map_err(|e| TsugiError::LedgerError(format!("Failed to prepare query: {e}")))?;

        let param_refs: Vec<&dyn rusqlite::types::ToSql> = param.iter().map(|p| p.as_ref()).collect();

        let results = stmt
            .query_map(param_refs.as_slice(), |row| {
                Ok(OperationRecord {
                    timestamp: row.get(0)?,
                    repo_path: row.get(1)?,
                    user_intent: row.get(2)?,
                    plan_source: row.get(3)?,
                    risk_tier: row.get(4)?,
                    commands_executed: row.get(5)?,
                    success: row.get::<_, i32>(6)? != 0,
                    undo_triggered: row.get::<_, i32>(7)? != 0,
                })
            })
            .map_err(|e| TsugiError::LedgerError(format!("Failed to query operations: {e}")))?;

        let mut ops = Vec::new();
        for result in results {
            ops.push(
                result.map_err(|e| TsugiError::LedgerError(format!("Row read error: {e}")))?,
            );
        }

        Ok(ops)
    }

    /// Persist one conversational REPL turn scoped to `repo_path`.
    pub fn insert_session_turn(
        &self,
        repo_path: &str,
        turn: &SessionTurn,
    ) -> Result<(), TsugiError> {
        let now = chrono::Utc::now().to_rfc3339();
        let commands_json =
            serde_json::to_string(&turn.commands_executed).unwrap_or_else(|_| "[]".to_string());
        self.conn
            .execute(
                "INSERT INTO session_turns (timestamp, repo_path, user_prompt, assistant_response, executed, commands_json, outcome_note)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    now,
                    repo_path,
                    turn.user_prompt,
                    turn.assistant_response,
                    turn.executed as i32,
                    commands_json,
                    turn.outcome_note,
                ],
            )
            .map_err(|e| TsugiError::LedgerError(format!("Failed to persist session turn: {e}")))?;
        Ok(())
    }

    /// Fetch up to `limit` most recent REPL turns for `repo_path`, ordered oldest-first.
    pub fn recent_session_turns(
        &self,
        repo_path: &str,
        limit: usize,
    ) -> Result<Vec<SessionTurn>, TsugiError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut stmt = self
            .conn
            .prepare(
                "SELECT user_prompt, assistant_response, executed, commands_json, outcome_note
                 FROM session_turns
                 WHERE repo_path = ?1
                 ORDER BY id DESC
                 LIMIT ?2",
            )
            .map_err(|e| {
                TsugiError::LedgerError(format!("Failed to prepare session turn query: {e}"))
            })?;
        let rows = stmt
            .query_map(params![repo_path, limit as i64], |row| {
                let cmd_json: String = row.get(3)?;
                let commands_executed: Vec<String> =
                    serde_json::from_str(&cmd_json).unwrap_or_default();
                Ok(SessionTurn {
                    user_prompt: row.get(0)?,
                    assistant_response: row.get(1)?,
                    executed: row.get::<_, i32>(2)? != 0,
                    commands_executed,
                    outcome_note: row.get(4)?,
                })
            })
            .map_err(|e| TsugiError::LedgerError(format!("Failed to query session turns: {e}")))?;
        let mut turns = Vec::new();
        for row in rows {
            turns.push(row.map_err(|e| TsugiError::LedgerError(format!("Row read error: {e}")))?);
        }
        turns.reverse();
        Ok(turns)
    }

    /// Delete all persisted REPL turns for `repo_path`.
    pub fn clear_session_turns(&self, repo_path: &str) -> Result<usize, TsugiError> {
        self.conn
            .execute(
                "DELETE FROM session_turns WHERE repo_path = ?1",
                params![repo_path],
            )
            .map_err(|e| TsugiError::LedgerError(format!("Failed to clear session turns: {e}")))
    }
}

/// A record of a completed tsugi operation.
#[derive(Debug, Clone)]
pub struct OperationRecord {
    pub timestamp: String,
    pub repo_path: String,
    pub user_intent: String,
    pub plan_source: String,
    pub risk_tier: String,
    pub commands_executed: String,
    pub success: bool,
    pub undo_triggered: bool,
}

/// Returns the default ledger database path.
pub fn default_ledger_path() -> PathBuf {
    crate::config::config_dir().join("ledger.sqlite")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_ledger_open_and_insert() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("test_ledger.sqlite");
        let ledger = Ledger::open(&db_path).unwrap();

        let snapshot = SnapshotRecord {
            id: "test-id-123".to_string(),
            timestamp: "2025-01-01T00:00:00Z".to_string(),
            repo_path: "/tmp/repo_a".to_string(),
            head_sha: "abc1234".to_string(),
            head_symbolic_ref: Some("refs/heads/main".to_string()),
            had_ongoing_op: false,
            stash_sha: Some("def5678".to_string()),
            plan_summary: "Test snapshot".to_string(),
            rolled_back: false,
            branch_refs: Vec::new(),
        };

        ledger.insert_snapshot(&snapshot).unwrap();

        let latest = ledger.get_latest_snapshot(None).unwrap();
        assert!(latest.is_some());
        assert_eq!(latest.unwrap().id, "test-id-123");

        let repo_a_latest = ledger.get_latest_snapshot(Some("/tmp/repo_a")).unwrap();
        assert!(repo_a_latest.is_some());
        assert_eq!(repo_a_latest.unwrap().id, "test-id-123");

        let repo_b_latest = ledger.get_latest_snapshot(Some("/tmp/repo_b")).unwrap();
        assert!(repo_b_latest.is_none());
    }

    #[test]
    fn test_ledger_mark_rolled_back() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("test_ledger.sqlite");
        let ledger = Ledger::open(&db_path).unwrap();

        let snapshot = SnapshotRecord {
            id: "rollback-test".to_string(),
            timestamp: "2025-01-01T00:00:00Z".to_string(),
            repo_path: "/tmp/repo_a".to_string(),
            head_sha: "abc1234".to_string(),
            head_symbolic_ref: None,
            had_ongoing_op: false,
            stash_sha: None,
            plan_summary: "Test".to_string(),
            rolled_back: false,
            branch_refs: Vec::new(),
        };

        ledger.insert_snapshot(&snapshot).unwrap();
        ledger
            .record_operation(
                "/tmp/repo_a",
                "test undo",
                "Tier0",
                "MUTATING_SAFE",
                &["git status".to_string()],
                true,
                Some("rollback-test"),
            )
            .unwrap();
        ledger.mark_rolled_back("rollback-test").unwrap();

        // After rollback, get_latest_snapshot should return None (filtered out)
        let latest = ledger.get_latest_snapshot(None).unwrap();
        assert!(latest.is_none());
        let ops = ledger.recent_operations(Some("/tmp/repo_a"), 5).unwrap();
        assert!(ops[0].undo_triggered);
    }

    #[test]
    fn test_cross_repository_snapshot_isolation() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("test_ledger.sqlite");
        let ledger = Ledger::open(&db_path).unwrap();

        let snapshot_a = SnapshotRecord {
            id: "snap-repo-a".to_string(),
            timestamp: "2025-01-01T10:00:00Z".to_string(),
            repo_path: "/repos/project_a".to_string(),
            head_sha: "commit_a".to_string(),
            head_symbolic_ref: Some("refs/heads/main".to_string()),
            had_ongoing_op: false,
            stash_sha: None,
            plan_summary: "Fix in A".to_string(),
            rolled_back: false,
            branch_refs: Vec::new(),
        };
        let snapshot_b = SnapshotRecord {
            id: "snap-repo-b".to_string(),
            timestamp: "2025-01-01T11:00:00Z".to_string(),
            repo_path: "/repos/project_b".to_string(),
            head_sha: "commit_b".to_string(),
            head_symbolic_ref: Some("refs/heads/main".to_string()),
            had_ongoing_op: false,
            stash_sha: None,
            plan_summary: "Fix in B".to_string(),
            rolled_back: false,
            branch_refs: Vec::new(),
        };

        ledger.insert_snapshot(&snapshot_a).unwrap();
        ledger.insert_snapshot(&snapshot_b).unwrap();

        // Querying project_a should only return snapshot_a, even though snapshot_b is newer
        let latest_a = ledger.get_latest_snapshot(Some("/repos/project_a")).unwrap();
        assert!(latest_a.is_some());
        assert_eq!(latest_a.unwrap().id, "snap-repo-a");

        // Querying project_b should return snapshot_b
        let latest_b = ledger.get_latest_snapshot(Some("/repos/project_b")).unwrap();
        assert!(latest_b.is_some());
        assert_eq!(latest_b.unwrap().id, "snap-repo-b");

        // Querying unknown repo should return None
        let latest_c = ledger.get_latest_snapshot(Some("/repos/project_c")).unwrap();
        assert!(latest_c.is_none());
    }

    #[test]
    fn test_record_operation() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("test_ledger.sqlite");
        let ledger = Ledger::open(&db_path).unwrap();

        ledger
            .record_operation(
                "/tmp/test-repo",
                "fix rebase",
                "Tier0",
                "MUTATING_SAFE",
                &["git rebase --continue".to_string()],
                true,
                None,
            )
            .unwrap();

        let count = ledger.operation_count("/tmp/test-repo").unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn test_session_turns_roundtrip_isolation_and_clear() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("test_ledger.sqlite");
        let ledger = Ledger::open(&db_path).unwrap();

        for i in 1..=3 {
            ledger
                .insert_session_turn(
                    "/repos/a",
                    &SessionTurn {
                        user_prompt: format!("q{i}"),
                        assistant_response: format!("a{i}"),
                        executed: i == 2,
                        commands_executed: if i == 2 {
                            vec!["git status".to_string()]
                        } else {
                            Vec::new()
                        },
                        outcome_note: Some(format!("note{i}")),
                    },
                )
                .unwrap();
        }
        ledger
            .insert_session_turn(
                "/repos/b",
                &SessionTurn {
                    user_prompt: "other".to_string(),
                    assistant_response: "resp".to_string(),
                    executed: false,
                    commands_executed: Vec::new(),
                    outcome_note: None,
                },
            )
            .unwrap();

        let recent_a = ledger.recent_session_turns("/repos/a", 2).unwrap();
        assert_eq!(recent_a.len(), 2);
        assert_eq!(recent_a[0].user_prompt, "q2");
        assert_eq!(recent_a[1].user_prompt, "q3");
        assert!(recent_a[0].executed);
        assert_eq!(recent_a[0].commands_executed, vec!["git status"]);

        assert_eq!(ledger.clear_session_turns("/repos/a").unwrap(), 3);
        assert!(ledger.recent_session_turns("/repos/a", 5).unwrap().is_empty());
        assert_eq!(ledger.recent_session_turns("/repos/b", 5).unwrap().len(), 1);
    }
}
