//! Core type definitions shared across all layers.
//!
//! These types form the contract between the probe (state collector), the resolution
//! engines (tier0 + LLM), the guardrail (policy enforcement), and the executor.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;

// ─────────────────────────────────────────────────────────────────────────────
// Repository State (output of Layer 1: Probe)
// ─────────────────────────────────────────────────────────────────────────────

/// Complete snapshot of the Git repository's current state, computed deterministically
/// via libgit2 in <10ms. This is the *only* input the LLM receives — it never sees
/// raw terminal output.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoState {
    /// Absolute path to the repository root.
    pub repo_root: PathBuf,

    /// Current HEAD state.
    pub head: HeadState,

    /// Any in-progress Git operation (rebase, merge, cherry-pick, etc.).
    pub ongoing_operation: Option<OngoingOperation>,

    /// Files with merge/rebase conflicts.
    pub conflicts: Vec<ConflictEntry>,

    /// Summary of the working tree status.
    pub working_tree: WorkingTreeSummary,

    /// Recent commit log (last 10 entries, one-line format).
    pub recent_commits: Vec<CommitEntry>,

    /// Recent reflog entries (last 10).
    pub recent_reflog: Vec<ReflogEntry>,

    /// Current branch tracking info (upstream, ahead/behind counts).
    pub tracking: Option<TrackingInfo>,

    /// Stash count.
    pub stash_count: usize,

    /// Whether the repo has submodules.
    pub has_submodules: bool,

    /// Safe rollback target (if identifiable).
    pub safe_rollback_ref: Option<String>,

    /// Active git worktrees.
    #[serde(default)]
    pub worktrees: Vec<WorktreeInfo>,

    /// Configured remotes.
    #[serde(default)]
    pub remotes: Vec<RemoteInfo>,

    /// Submodule states.
    #[serde(default)]
    pub submodules: Vec<SubmoduleState>,

    /// Whether the repo is a shallow clone.
    #[serde(default)]
    pub is_shallow: bool,

    /// Large files staged in the index (e.g. >5MB without LFS).
    #[serde(default)]
    pub large_files: Vec<LargeFileEntry>,

    /// Installed hooks.
    #[serde(default)]
    pub installed_hooks: Vec<HookInfo>,

    /// Graph metrics (branches, tags, merge commits).
    #[serde(default)]
    pub graph_metrics: Option<CommitGraphMetrics>,

    /// Incoming commits on upstream or merge target not yet integrated into HEAD.
    #[serde(default)]
    pub incoming_commits: Vec<CommitEntry>,

    /// Local and remote branch names.
    #[serde(default)]
    pub branches: Vec<String>,
}

/// Information about a linked git worktree.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreeInfo {
    pub name: String,
    pub path: PathBuf,
    pub is_locked: bool,
    pub is_prunable: bool,
    pub head_branch: Option<String>,
}

/// Remote tracking configuration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteInfo {
    pub name: String,
    pub fetch_url: Option<String>,
    pub push_url: Option<String>,
}

/// Information about a git submodule.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SubmoduleState {
    pub name: String,
    pub path: String,
    pub url: Option<String>,
    pub head_commit: Option<String>,
    pub is_initialized: bool,
    pub is_dirty: bool,
}

/// Large file entry in index (>5MB or matching known large file patterns).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LargeFileEntry {
    pub path: String,
    pub size_bytes: usize,
    pub is_lfs_tracked: bool,
}

/// Git hook information.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HookInfo {
    pub name: String,
    pub is_active: bool,
}

/// Graph metrics about the repository commit history.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CommitGraphMetrics {
    pub local_branch_count: usize,
    pub remote_branch_count: usize,
    pub tag_count: usize,
    pub merge_commit_ratio: f32,
    pub has_wip_commits: bool,
}

/// A conversation turn in a REPL session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionTurn {
    pub user_prompt: String,
    pub assistant_response: String,
    pub executed: bool,
    #[serde(default)]
    pub commands_executed: Vec<String>,
    #[serde(default)]
    pub outcome_note: Option<String>,
}

/// Structured question/answer exchange passed into post-clarification planning.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClarificationContext {
    pub question: String,
    pub answer: String,
}

/// Output captured from a read-only agent inspection step.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentObservation {
    pub cmd: String,
    pub output: String,
}

/// Structured decision emitted by an agentic reasoning step.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AgentDecision {
    /// Gather additional read-only Git context before choosing mutations.
    Inspect {
        thought: String,
        cmds: Vec<String>,
    },
    /// Gather repository context via bounded read-only codebase tools.
    ReadOnlyTools {
        thought: String,
        calls: Vec<ReadOnlyToolCall>,
    },
    /// Delegate specific conflicted paths to the 3-way semantic conflict synthesizer.
    ResolveConflict {
        thought: String,
        files: Vec<String>,
    },
    /// Ask the developer a clarifying question before making an ambiguous choice.
    AskClarification {
        thought: String,
        question: String,
    },
    /// Reply directly with a factual answer or no-op report (e.g. branch already up to date).
    Reply {
        thought: String,
        reply: String,
    },
    /// Execute a concrete Git resolution plan.
    Plan(ResolutionPlan),
}

/// Bounded read-only codebase inspection tool calls available on escalated routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReadOnlyToolCall {
    ReadFile {
        path: String,
        start: Option<usize>,
        end: Option<usize>,
    },
    SearchCode {
        query: String,
        path: Option<String>,
    },
    SearchRegex {
        query: String,
        path: Option<String>,
        case_insensitive: bool,
    },
    ListFiles {
        path: Option<String>,
        pattern: Option<String>,
    },
    GitShowCommit {
        sha: String,
        path: Option<String>,
    },
    ListAllConflicts,
}

impl ReadOnlyToolCall {
    /// Compact human-readable command label for `AgentObservation.cmd`.
    pub fn display_label(&self) -> String {
        match self {
            Self::ReadFile { path, start, end } => match (start, end) {
                (Some(s), Some(e)) => format!("read_file({path}, {s}..{e})"),
                (Some(s), None) => format!("read_file({path}, {s}..)"),
                (None, Some(e)) => format!("read_file({path}, 1..{e})"),
                (None, None) => format!("read_file({path})"),
            },
            Self::SearchCode { query, path } => match path {
                Some(p) => format!("search_code(\"{query}\", {p})"),
                None => format!("search_code(\"{query}\")"),
            },
            Self::SearchRegex {
                query,
                path,
                case_insensitive,
            } => {
                let flags = if *case_insensitive { ", regex, i" } else { ", regex" };
                match path {
                    Some(p) => format!("search_code(\"{query}\", {p}{flags})"),
                    None => format!("search_code(\"{query}\"{flags})"),
                }
            }
            Self::ListFiles { path, pattern } => match (path, pattern) {
                (Some(p), Some(pat)) => format!("list_files({p}, \"{pat}\")"),
                (Some(p), None) => format!("list_files({p})"),
                (None, Some(pat)) => format!("list_files(\".\", \"{pat}\")"),
                (None, None) => "list_files()".to_string(),
            },
            Self::GitShowCommit { sha, path } => match path {
                Some(p) => format!("git_show_commit({sha}, {p})"),
                None => format!("git_show_commit({sha})"),
            },
            Self::ListAllConflicts => "list_all_conflicts()".to_string(),
        }
    }
}

/// Output from the 3-way semantic conflict synthesizer for a single conflicted file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeSynthesis {
    pub file_path: String,
    pub resolved_content: String,
    pub rationale: String,
    pub confidence: f64,
}

/// HEAD can be attached to a branch, detached at a commit, or unborn (empty repo).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum HeadState {
    Attached {
        branch: String,
        commit_sha: String,
    },
    Detached {
        commit_sha: String,
    },
    Unborn {
        branch: String,
    },
}

/// An in-progress multi-step Git operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum OngoingOperation {
    Merge {
        /// SHA of the commit being merged.
        merge_head: String,
    },
    Rebase {
        /// Interactive or non-interactive.
        interactive: bool,
        /// Current step (1-indexed).
        current_step: Option<usize>,
        /// Total steps.
        total_steps: Option<usize>,
        /// The branch being rebased onto.
        onto_branch: Option<String>,
    },
    CherryPick {
        cherry_pick_head: String,
    },
    Revert {
        revert_head: String,
    },
    Bisect {
        good: Option<String>,
        bad: Option<String>,
    },
    ApplyMailbox,
}

/// Extracted conflict hunk lines for inspection and resolution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictHunk {
    pub file_path: String,
    pub ours_branch: String,
    pub theirs_branch: String,
    pub ours_content: Vec<String>,
    pub theirs_content: Vec<String>,
    /// Up to 15 raw lines from <<<<<<< through >>>>>>> inclusive.
    #[serde(default)]
    pub raw_lines: Vec<String>,
    pub total_lines: usize,
}

/// A file with an active conflict.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictEntry {
    pub path: String,
    pub conflict_type: ConflictType,
    #[serde(default)]
    pub primary_hunk: Option<ConflictHunk>,
    #[serde(default)]
    pub hunks: Vec<ConflictHunk>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ConflictType {
    BothModified,
    DeletedByUs,
    DeletedByThem,
    BothAdded,
    RenamedModified,
    Unknown,
}

/// Compact summary of the working tree status.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkingTreeSummary {
    pub staged_new: usize,
    pub staged_modified: usize,
    pub staged_deleted: usize,
    pub staged_renamed: usize,
    pub unstaged_modified: usize,
    pub unstaged_deleted: usize,
    pub untracked: usize,
    /// Files matching patterns in `.gitignore` that are tracked (potential secrets).
    pub ignored_but_tracked: usize,
    /// Actual staged file paths with status indicators (e.g. "M src/auth.rs", "A src/config.rs"), capped at 20.
    #[serde(default)]
    pub staged_files: Vec<String>,
    /// Actual unstaged modified/deleted file paths (e.g. "M src/api.rs", "D README.md"), capped at 20.
    #[serde(default)]
    pub unstaged_files: Vec<String>,
    /// Actual untracked file paths (e.g. "notes.txt"), capped at 20.
    #[serde(default)]
    pub untracked_files: Vec<String>,
}

impl WorkingTreeSummary {
    /// Returns true if there are any staged, unstaged, or untracked changes.
    pub fn has_changes(&self) -> bool {
        self.staged_new > 0
            || self.staged_modified > 0
            || self.staged_deleted > 0
            || self.staged_renamed > 0
            || self.unstaged_modified > 0
            || self.unstaged_deleted > 0
            || self.untracked > 0
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Commit Splitting Types
// ─────────────────────────────────────────────────────────────────────────────

/// Status of a changed file in the working tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileDeltaStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
    Untracked,
}

impl std::fmt::Display for FileDeltaStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Added => write!(f, "added"),
            Self::Modified => write!(f, "modified"),
            Self::Deleted => write!(f, "deleted"),
            Self::Renamed => write!(f, "renamed"),
            Self::Untracked => write!(f, "untracked"),
        }
    }
}

/// Metadata for a changed file in the working tree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangedFile {
    pub path: String,
    pub status: FileDeltaStatus,
    pub additions: usize,
    pub deletions: usize,
    /// Up to 10 lines of leading diff summary for semantic categorization
    pub diff_preview: String,
}

/// A single proposed commit within a split plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedCommit {
    pub commit_type: String,       // feat, fix, docs, test, refactor, chore, perf, style, ci
    pub scope: Option<String>,     // e.g. core, cli, safety, deps
    pub message: String,           // Conventional Commit message: "feat(core): add safety vault"
    pub explanation: String,       // Why these files are grouped together
    pub files: Vec<String>,        // File paths belonging to this commit
}

/// Full execution plan for splitting working tree changes into atomic commits.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SplitCommitPlan {
    pub summary: String,
    pub commits: Vec<ProposedCommit>,
    #[serde(default)]
    pub unassigned_files: Vec<String>,
}

/// A single commit entry for the recent log.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitEntry {
    pub sha_short: String,
    pub message_oneline: String,
    pub author: String,
    pub timestamp: String,
    pub decorations: Vec<String>,
}

/// A single reflog entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReflogEntry {
    pub index: usize,
    pub sha_short: String,
    pub action: String,
    pub message: String,
}

/// Branch tracking information.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackingInfo {
    pub upstream: String,
    pub ahead: usize,
    pub behind: usize,
}

// ─────────────────────────────────────────────────────────────────────────────
// Resolution Plan (output of Layer 2/3: Tier0 or LLM Engine)
// ─────────────────────────────────────────────────────────────────────────────

/// A structured resolution plan — the universal output format for both the Tier-0
/// fast-path engine and the LLM inference engine. Enforced via GBNF grammar when
/// generated by the model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolutionPlan {
    /// Human-readable diagnosis of the root cause.
    pub root_cause: String,

    /// Risk classification for the planned operation.
    pub risk_tier: RiskTier,

    /// Steps to execute, in order.
    pub execution_steps: Vec<ExecutionStep>,

    /// Command to fully reverse the operation if anything goes wrong.
    pub rollback_cmd: String,

    /// Which engine produced this plan.
    pub source: PlanSource,

    /// Confidence score (0.0 – 1.0). Tier-0 plans always have 1.0.
    pub confidence: f64,
}

/// Risk classification that determines the level of user confirmation required.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RiskTier {
    /// Read-only or trivially reversible (e.g., `git stash`, `git checkout -- file`).
    ReadOnly,

    /// Mutating but safely reversible (e.g., `git checkout -b`, `git rebase --continue`).
    MutatingSafe,

    /// Potentially destructive — requires explicit user confirmation
    /// (e.g., `git reset --hard`, `git push --force-with-lease`).
    MutatingDangerous,

    /// History-rewriting operation that affects remote collaborators
    /// (e.g., `git push --force` to shared branches).
    HistoryRewrite,
}

/// A single step in the resolution plan.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionStep {
    /// The exact Git command to execute.
    pub cmd: String,

    /// Human-readable explanation of what this step does.
    pub explanation: String,

    /// Whether this step requires user confirmation before execution.
    pub requires_confirmation: bool,
}

/// Which engine produced the resolution plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlanSource {
    /// Deterministic Tier-0 fast-path pattern match.
    Tier0,
    /// LLM inference (Qwen2.5-Coder-1.5B primary).
    LlmPrimary,
    /// LLM inference (Qwen3-0.6B low-memory fallback).
    LlmFallback,
}

// ─────────────────────────────────────────────────────────────────────────────
// Snapshot & Ledger Types (Layer 4: Guardrail)
// ─────────────────────────────────────────────────────────────────────────────

/// A snapshot record stored in the local SQLite audit ledger.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotRecord {
    /// Unique ID for this snapshot.
    pub id: String,

    /// Timestamp when the snapshot was taken.
    pub timestamp: String,

    /// Absolute path to the repository root.
    #[serde(default)]
    pub repo_path: String,

    /// HEAD SHA at snapshot time.
    pub head_sha: String,

    /// Original symbolic HEAD ref (e.g. `refs/heads/main`) when attached, or `None` if detached.
    #[serde(default)]
    pub head_symbolic_ref: Option<String>,

    /// Whether an ongoing multi-step operation (rebase/merge/cherry-pick/revert) was active at snapshot time.
    #[serde(default)]
    pub had_ongoing_op: bool,

    /// Stash object SHA (created via `git stash create`) if dirty working tree.
    pub stash_sha: Option<String>,

    /// The resolution plan that triggered this snapshot.
    pub plan_summary: String,

    /// Whether this snapshot has been used for rollback.
    pub rolled_back: bool,

    /// Pre-operation local branch tips (`(ref_name, sha)`) captured for multi-branch rollback.
    #[serde(default)]
    pub branch_refs: Vec<(String, String)>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Engine Configuration
// ─────────────────────────────────────────────────────────────────────────────

/// Model tier selection based on available system memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModelTier {
    /// Qwen2.5-Coder-1.5B-Instruct (IQ4_XS) — ~840MB RAM. Default when >= 1.2GB free.
    Primary,
    /// Qwen3-0.6B (Q5_K_M) — ~420MB RAM. Fallback when < 1.2GB free.
    Fallback,
}

/// Wire protocol spoken by an escalated inference endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendProtocol {
    OpenAiCompatible,
    Anthropic,
    Gemini,
}

/// Task classification used to decide between local 1.5B inference and an escalated backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscalationTaskKind {
    SimpleGitOrDiagnose,
    AgentPlanning,
    SemanticConflict,
    MultiFileMerge,
    FailedVerificationRepair,
    SplitOrExplain,
}

/// Concrete inference destination selected by the hybrid router.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InferenceRoute {
    Local1_5B,
    Escalated(EscalatedEndpoint),
}

/// Dynamic context, output, and step budgets resolved per inference regime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InferenceBudgets {
    pub context_tokens: usize,
    pub plan_generation_tokens: usize,
    pub merge_generation_tokens: usize,
    pub split_generation_tokens: usize,
    pub explain_generation_tokens: usize,
    pub max_agent_steps: usize,
    pub max_recovery_steps: usize,
    pub fact_sheet_char_limit: usize,
    pub explain_fact_sheet_char_limit: usize,
    pub inspect_char_limit: usize,
    pub history_limit: usize,
    pub observation_limit: usize,
    pub hunk_context_lines: usize,
    pub hunk_snippet_char_limit: usize,
    pub whole_file_escalation_max_chars: usize,
    pub verify_tail_char_limit: usize,
    pub split_max_files: usize,
    pub split_prompt_char_limit: usize,
    pub split_preview_lines: usize,
    pub use_expanded_fact_sheet: bool,
}

/// Return `true` when local inference is configured with a larger context window (> 4096 tokens).
pub fn is_stronger_local_model(config: &TsugiConfig) -> bool {
    config.max_context_tokens > 4096
}

/// Resolve dynamic context, generation, step, and prompt budgets for the active inference route.
pub fn resolve_inference_budgets(
    route: &InferenceRoute,
    config: &TsugiConfig,
) -> InferenceBudgets {
    match route {
        InferenceRoute::Local1_5B if !is_stronger_local_model(config) => InferenceBudgets {
            context_tokens: config.max_context_tokens.max(2048),
            plan_generation_tokens: config.max_generation_tokens.clamp(256, 384),
            merge_generation_tokens: config.max_generation_tokens.max(512),
            split_generation_tokens: config.max_generation_tokens.max(768),
            explain_generation_tokens: 256,
            max_agent_steps: config.max_agent_steps.clamp(1, 6),
            max_recovery_steps: 3,
            fact_sheet_char_limit: 4500,
            explain_fact_sheet_char_limit: 2000,
            inspect_char_limit: 1200,
            history_limit: 3,
            observation_limit: 5,
            hunk_context_lines: 15,
            hunk_snippet_char_limit: 1200,
            whole_file_escalation_max_chars: 24_000,
            verify_tail_char_limit: 2_000,
            split_max_files: 30,
            split_prompt_char_limit: 3600,
            split_preview_lines: 2,
            use_expanded_fact_sheet: false,
        },
        InferenceRoute::Local1_5B => {
            let ctx = config.max_context_tokens.clamp(4_096, 32_768);
            InferenceBudgets {
                context_tokens: ctx,
                plan_generation_tokens: config.max_generation_tokens.clamp(512, 2048),
                merge_generation_tokens: config.max_generation_tokens.clamp(768, 4096),
                split_generation_tokens: config.max_generation_tokens.clamp(1024, 4096),
                explain_generation_tokens: config.max_generation_tokens.clamp(384, 1024),
                max_agent_steps: config.max_agent_steps.clamp(1, 12),
                max_recovery_steps: config.max_agent_steps.clamp(3, 6),
                fact_sheet_char_limit: ctx.saturating_mul(2).clamp(6_000, 32_000),
                explain_fact_sheet_char_limit: ctx.clamp(4_000, 16_000),
                inspect_char_limit: (ctx / 2).clamp(2_400, 12_000),
                history_limit: 6,
                observation_limit: 10,
                hunk_context_lines: 35,
                hunk_snippet_char_limit: 3_000,
                whole_file_escalation_max_chars: (ctx.saturating_mul(3) / 4).clamp(12_000, 24_000),
                verify_tail_char_limit: (ctx / 4).clamp(2_000, 8_000),
                split_max_files: 60,
                split_prompt_char_limit: ctx.saturating_mul(2).clamp(6_000, 24_000),
                split_preview_lines: 8,
                use_expanded_fact_sheet: ctx >= 8192,
            }
        }
        InferenceRoute::Escalated(endpoint) => {
            let ctx = endpoint.context_tokens.clamp(4_096, 128_000);
            let gen_tokens = endpoint.generation_tokens.clamp(512, 16_384);
            InferenceBudgets {
                context_tokens: ctx,
                plan_generation_tokens: gen_tokens,
                merge_generation_tokens: gen_tokens,
                split_generation_tokens: gen_tokens,
                explain_generation_tokens: gen_tokens,
                max_agent_steps: endpoint.max_agent_steps.clamp(1, 20),
                max_recovery_steps: endpoint.max_agent_steps.clamp(1, 8),
                fact_sheet_char_limit: ctx,
                explain_fact_sheet_char_limit: ctx,
                inspect_char_limit: (ctx / 2).clamp(4_000, 32_000),
                history_limit: 10,
                observation_limit: 16,
                hunk_context_lines: 60,
                hunk_snippet_char_limit: (ctx / 4).clamp(4_000, 16_000),
                whole_file_escalation_max_chars: (ctx.saturating_mul(3) / 4).clamp(12_000, 64_000),
                verify_tail_char_limit: (ctx.saturating_mul(3) / 8).clamp(4_000, 24_000),
                split_max_files: 100,
                split_prompt_char_limit: (ctx.saturating_mul(7) / 8).clamp(4_096, 128_000),
                split_preview_lines: 25,
                use_expanded_fact_sheet: true,
            }
        }
    }
}

/// Resolved endpoint metadata and expanded budgets for an escalated inference call.
#[derive(Clone, PartialEq, Eq)]
pub struct EscalatedEndpoint {
    pub base_url: String,
    pub model: String,
    pub protocol: BackendProtocol,
    pub api_key_env: Option<String>,
    pub inline_api_key: Option<String>,
    pub context_tokens: usize,
    pub generation_tokens: usize,
    pub max_agent_steps: usize,
    pub source_is_merge_config: bool,
}

impl fmt::Debug for EscalatedEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EscalatedEndpoint")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("protocol", &self.protocol)
            .field("api_key_env", &self.api_key_env)
            .field(
                "inline_api_key",
                &self.inline_api_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("context_tokens", &self.context_tokens)
            .field("generation_tokens", &self.generation_tokens)
            .field("max_agent_steps", &self.max_agent_steps)
            .field("source_is_merge_config", &self.source_is_merge_config)
            .finish()
    }
}

/// Runtime configuration for the tsugi engine.
#[derive(Clone, Serialize, Deserialize)]
pub struct TsugiConfig {
    /// Path to the primary GGUF model file.
    pub primary_model_path: Option<PathBuf>,

    /// Path to the fallback GGUF model file.
    pub fallback_model_path: Option<PathBuf>,

    /// Maximum context length (in tokens) for inference.
    pub max_context_tokens: usize,

    /// Maximum generation tokens.
    pub max_generation_tokens: usize,

    /// Memory threshold (in bytes) below which the engine falls back to the smaller model.
    pub fallback_memory_threshold_bytes: u64,

    /// Whether to require explicit confirmation for dangerous operations.
    pub require_confirmation_for_dangerous: bool,

    /// Whether to auto-create snapshots before mutations.
    pub auto_snapshot: bool,

    /// Path to the GBNF grammar file for constrained generation.
    pub grammar_path: Option<PathBuf>,

    /// Number of threads for llama.cpp inference.
    pub n_threads: usize,

    /// Enable prompt lookup decoding for CPU speedup.
    pub prompt_lookup_decoding: bool,

    /// Optional HTTP endpoint for local llama-server (e.g. "http://127.0.0.1:8080").
    #[serde(default)]
    pub llama_server_url: Option<String>,

    /// Explicit path to llama-cli executable.
    #[serde(default)]
    pub llama_cli_path: Option<PathBuf>,

    /// Explicit path to llama-server executable.
    #[serde(default)]
    pub llama_server_path: Option<PathBuf>,

    /// Whether to inject few-shot examples in the system prompt (enabled for stock base models,
    /// disabled for fine-tuned tsugi checkpoints so runtime matches training SYSTEM_PROMPT).
    #[serde(default)]
    pub use_few_shot_examples: bool,

    /// Optional OpenAI-compatible API base URL (e.g., Ollama / vLLM / enterprise gateway)
    /// used as an optional reasoning or semantic conflict-synthesis backend.
    #[serde(default)]
    pub openai_api_base: Option<String>,

    /// Model name to send to `openai_api_base` (e.g., "qwen2.5-coder:7b").
    #[serde(default)]
    pub openai_model: Option<String>,

    /// Environment variable name holding the bearer API key for `openai_api_base`.
    #[serde(default)]
    pub openai_api_key_env: Option<String>,

    /// Optional post-merge verification command run after AI conflict synthesis (e.g. "cargo check").
    #[serde(default)]
    pub conflict_verify_cmd: Option<String>,

    /// Enable the multi-step `tsugi_agent_step.gbnf` schema for INSPECT / RESOLVE_CONFLICT / PLAN actions.
    #[serde(default = "default_true")]
    pub agentic_step_mode: bool,

    /// Maximum agentic reasoning/inspection iterations per user request.
    #[serde(default = "default_max_agent_steps")]
    pub max_agent_steps: usize,

    /// Allow force-pushing or force-deleting protected branches (`protected_branches`).
    #[serde(default)]
    pub allow_protected_branch_rewrite: bool,

    /// Protected branch names or prefix patterns (trailing `*`) blocked from force-push/delete by default.
    #[serde(default = "default_protected_branches")]
    pub protected_branches: Vec<String>,

    /// Idle timeout (seconds) after which the auto-managed llama-server daemon exits cleanly.
    #[serde(default = "default_daemon_idle_timeout_secs")]
    pub daemon_idle_timeout_secs: u64,

    /// Preferred localhost port for the auto-managed llama-server daemon.
    #[serde(default = "default_daemon_port")]
    pub daemon_port: u16,

    /// Quantize llama-server KV cache (q8_0) to conserve RAM on 8 GB CPU-only laptops.
    #[serde(default = "default_true")]
    pub enable_kv_cache_quant: bool,

    /// Dedicated endpoint base URL for escalated merges, semantic conflicts, and verification repairs.
    #[serde(default)]
    pub merge_api_base: Option<String>,

    /// Model ID for `merge_api_base` (e.g., `qwen2.5-coder:14b`, `claude-sonnet-4-20250514`, `gpt-4o`, `gemini-2.5-pro`).
    #[serde(default)]
    pub merge_model: Option<String>,

    /// Optional inline API key for `merge_api_base` (redacted in `Debug` output).
    #[serde(default)]
    pub merge_api_key: Option<String>,

    /// Environment variable name holding the API key for `merge_api_base`.
    #[serde(default)]
    pub merge_api_key_env: Option<String>,

    /// Explicit protocol override for `merge_api_base` (`None` infers from URL).
    #[serde(default)]
    pub merge_protocol: Option<BackendProtocol>,

    /// Optional protocol override for `openai_api_base` (`None` infers from URL).
    #[serde(default)]
    pub openai_protocol: Option<BackendProtocol>,

    /// Route active conflict synthesis to escalated backend when configured.
    #[serde(default = "default_true")]
    pub escalate_semantic_conflicts: bool,

    /// Route multi-file merge planning/resolution (`conflicts.len() > 1`) to escalated backend when configured.
    #[serde(default = "default_true")]
    pub escalate_multi_file_merges: bool,

    /// Route failed verification repair & mid-plan recovery to escalated backend when configured.
    #[serde(default = "default_true")]
    pub escalate_failed_repairs: bool,

    /// Whether unreachable/failing escalation falls back to local 1.5B for non-repair tasks.
    #[serde(default = "default_true")]
    pub escalation_fallback_to_local: bool,

    /// Context window budget for escalated backends.
    #[serde(default = "default_escalated_context_tokens")]
    pub escalated_context_tokens: usize,

    /// Max output tokens for escalated backends.
    #[serde(default = "default_escalated_generation_tokens")]
    pub escalated_generation_tokens: usize,

    /// Max agent loop iterations for escalated backends.
    #[serde(default = "default_escalated_max_agent_steps")]
    pub escalated_max_agent_steps: usize,

    /// Bounded compile/test repair iterations (runtime clamped to `2..=4`, default `3`).
    #[serde(default = "default_max_repair_iterations")]
    pub max_repair_iterations: usize,

    /// Enable repo-wide verification command auto-detection when `conflict_verify_cmd` is unset.
    #[serde(default = "default_true")]
    pub auto_detect_verify_cmd: bool,

    /// Opt-in permission for escalated models to perform bounded non-Git file edits & test/build verification.
    #[serde(default)]
    pub allow_escalated_file_edits: bool,
}

impl fmt::Debug for TsugiConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TsugiConfig")
            .field("primary_model_path", &self.primary_model_path)
            .field("fallback_model_path", &self.fallback_model_path)
            .field("max_context_tokens", &self.max_context_tokens)
            .field("max_generation_tokens", &self.max_generation_tokens)
            .field("fallback_memory_threshold_bytes", &self.fallback_memory_threshold_bytes)
            .field("require_confirmation_for_dangerous", &self.require_confirmation_for_dangerous)
            .field("auto_snapshot", &self.auto_snapshot)
            .field("grammar_path", &self.grammar_path)
            .field("n_threads", &self.n_threads)
            .field("prompt_lookup_decoding", &self.prompt_lookup_decoding)
            .field("llama_server_url", &self.llama_server_url)
            .field("llama_cli_path", &self.llama_cli_path)
            .field("llama_server_path", &self.llama_server_path)
            .field("use_few_shot_examples", &self.use_few_shot_examples)
            .field("openai_api_base", &self.openai_api_base)
            .field("openai_model", &self.openai_model)
            .field("openai_api_key_env", &self.openai_api_key_env)
            .field("conflict_verify_cmd", &self.conflict_verify_cmd)
            .field("agentic_step_mode", &self.agentic_step_mode)
            .field("max_agent_steps", &self.max_agent_steps)
            .field("allow_protected_branch_rewrite", &self.allow_protected_branch_rewrite)
            .field("protected_branches", &self.protected_branches)
            .field("daemon_idle_timeout_secs", &self.daemon_idle_timeout_secs)
            .field("daemon_port", &self.daemon_port)
            .field("enable_kv_cache_quant", &self.enable_kv_cache_quant)
            .field("merge_api_base", &self.merge_api_base)
            .field("merge_model", &self.merge_model)
            .field(
                "merge_api_key",
                &self.merge_api_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("merge_api_key_env", &self.merge_api_key_env)
            .field("merge_protocol", &self.merge_protocol)
            .field("openai_protocol", &self.openai_protocol)
            .field("escalate_semantic_conflicts", &self.escalate_semantic_conflicts)
            .field("escalate_multi_file_merges", &self.escalate_multi_file_merges)
            .field("escalate_failed_repairs", &self.escalate_failed_repairs)
            .field("escalation_fallback_to_local", &self.escalation_fallback_to_local)
            .field("escalated_context_tokens", &self.escalated_context_tokens)
            .field("escalated_generation_tokens", &self.escalated_generation_tokens)
            .field("escalated_max_agent_steps", &self.escalated_max_agent_steps)
            .field("max_repair_iterations", &self.max_repair_iterations)
            .field("auto_detect_verify_cmd", &self.auto_detect_verify_cmd)
            .field("allow_escalated_file_edits", &self.allow_escalated_file_edits)
            .finish()
    }
}

impl TsugiConfig {
    /// Return `max_repair_iterations` clamped to the safe runtime range `2..=4`.
    pub fn effective_repair_iterations(&self) -> usize {
        clamp_repair_iterations(self.max_repair_iterations)
    }
}

/// Clamp configured repair iterations to the safe bounded range `2..=4`.
pub fn clamp_repair_iterations(iterations: usize) -> usize {
    iterations.clamp(2, 4)
}

fn default_escalated_context_tokens() -> usize {
    32768
}

fn default_escalated_generation_tokens() -> usize {
    4096
}

fn default_escalated_max_agent_steps() -> usize {
    12
}

fn default_max_repair_iterations() -> usize {
    3
}

fn default_max_agent_steps() -> usize {
    4
}

fn default_true() -> bool {
    true
}

fn default_protected_branches() -> Vec<String> {
    vec![
        "main".to_string(),
        "master".to_string(),
        "release/*".to_string(),
    ]
}

fn default_daemon_idle_timeout_secs() -> u64 {
    300
}

fn default_daemon_port() -> u16 {
    8089
}

// ─────────────────────────────────────────────────────────────────────────────
// Error Types
// ─────────────────────────────────────────────────────────────────────────────

/// Errors that can occur in the tsugi-core library.
#[derive(Debug, thiserror::Error)]
pub enum TsugiError {
    #[error("Git repository error: {0}")]
    Git(#[from] git2::Error),

    #[error("Repository not found at: {path}")]
    RepoNotFound { path: PathBuf },

    #[error("No ongoing Git operation detected — nothing to fix")]
    NoIssueDetected,

    #[error("Model file not found at: {path}")]
    ModelNotFound { path: PathBuf },

    #[error("Inference engine error: {0}")]
    InferenceError(String),

    #[error("Guardrail policy violation: {0}")]
    PolicyViolation(String),

    #[error("Snapshot creation failed: {0}")]
    SnapshotFailed(String),

    #[error("Ledger database error: {0}")]
    LedgerError(String),

    #[error("Command execution failed: {cmd} — {reason}")]
    ExecutionFailed { cmd: String, reason: String },

    #[error("Configuration error: {0}")]
    ConfigError(String),

    #[error("Insufficient memory: available {available_mb}MB, required {required_mb}MB")]
    InsufficientMemory { available_mb: u64, required_mb: u64 },
}

// ─────────────────────────────────────────────────────────────────────────────
// Display implementations for terminal rendering
// ─────────────────────────────────────────────────────────────────────────────

impl fmt::Display for HeadState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HeadState::Attached { branch, commit_sha } => {
                write!(f, "ATTACHED to {branch} ({sha})", sha = &commit_sha[..7.min(commit_sha.len())])
            }
            HeadState::Detached { commit_sha } => {
                write!(f, "DETACHED at {sha}", sha = &commit_sha[..7.min(commit_sha.len())])
            }
            HeadState::Unborn { branch } => {
                write!(f, "UNBORN ({branch}, no commits yet)")
            }
        }
    }
}

impl fmt::Display for OngoingOperation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OngoingOperation::Merge { merge_head } => {
                write!(f, "MERGE in progress (merging {sha})", sha = &merge_head[..7.min(merge_head.len())])
            }
            OngoingOperation::Rebase { interactive, current_step, total_steps, onto_branch } => {
                let mode = if *interactive { "INTERACTIVE_REBASE" } else { "REBASE" };
                match (current_step, total_steps) {
                    (Some(cur), Some(total)) => write!(f, "{mode} in progress (step {cur}/{total})"),
                    _ => write!(f, "{mode} in progress"),
                }?;
                if let Some(onto) = onto_branch {
                    write!(f, " onto {onto}")?;
                }
                Ok(())
            }
            OngoingOperation::CherryPick { cherry_pick_head } => {
                write!(f, "CHERRY-PICK in progress ({sha})",
                    sha = &cherry_pick_head[..7.min(cherry_pick_head.len())])
            }
            OngoingOperation::Revert { revert_head } => {
                write!(f, "REVERT in progress ({sha})",
                    sha = &revert_head[..7.min(revert_head.len())])
            }
            OngoingOperation::Bisect { .. } => write!(f, "BISECT in progress"),
            OngoingOperation::ApplyMailbox => write!(f, "APPLY-MAILBOX in progress"),
        }
    }
}

impl fmt::Display for RiskTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RiskTier::ReadOnly => write!(f, "READ_ONLY"),
            RiskTier::MutatingSafe => write!(f, "MUTATING_SAFE"),
            RiskTier::MutatingDangerous => write!(f, "MUTATING_DANGEROUS"),
            RiskTier::HistoryRewrite => write!(f, "HISTORY_REWRITE"),
        }
    }
}

impl fmt::Display for PlanSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlanSource::Tier0 => write!(f, "Tier-0 (deterministic)"),
            PlanSource::LlmPrimary => write!(f, "Qwen2.5-Coder-1.5B"),
            PlanSource::LlmFallback => write!(f, "Qwen3-0.6B (low-memory)"),
        }
    }
}

impl fmt::Display for ConflictType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConflictType::BothModified => write!(f, "both_modified"),
            ConflictType::DeletedByUs => write!(f, "deleted_by_us"),
            ConflictType::DeletedByThem => write!(f, "deleted_by_them"),
            ConflictType::BothAdded => write!(f, "both_added"),
            ConflictType::RenamedModified => write!(f, "renamed_modified"),
            ConflictType::Unknown => write!(f, "unknown"),
        }
    }
}

impl RepoState {
    /// Render this state as the compact Symbolic State Fact Sheet (<= 250 tokens)
    /// that gets fed to the LLM.
    pub fn to_fact_sheet(&self) -> String {
        let mut lines = Vec::with_capacity(16);

        lines.push("[REPO_STATE]".to_string());
        lines.push(format!("HEAD: {}", self.head));

        if !self.branches.is_empty() {
            let branch_list: Vec<String> = self.branches.iter().take(20).map(|b| format!("\"{}\"", b)).collect();
            lines.push(format!("BRANCHES: [{}]", branch_list.join(", ")));
        }

        if let Some(ref op) = self.ongoing_operation {
            lines.push(format!("ONGOING_OP: {op}"));
        } else {
            lines.push("ONGOING_OP: NONE".to_string());
        }

        if self.conflicts.is_empty() {
            lines.push("CONFLICTS: NONE".to_string());
        } else {
            let conflict_list: Vec<String> = self.conflicts.iter()
                .map(|c| format!("\"{}\" ({})", c.path, c.conflict_type))
                .collect();
            lines.push(format!("CONFLICTS: [{}]", conflict_list.join(", ")));

            lines.push("CONFLICT_HUNKS:".to_string());
            let mut preview_count = 0;
            for c in &self.conflicts {
                if preview_count >= 5 {
                    break;
                }
                if let Some(ref hunk) = c.primary_hunk {
                    lines.push(format!(
                        "CONFLICT_PREVIEW for \"{}\" (ours<{}> vs theirs<{}>):",
                        hunk.file_path, hunk.ours_branch, hunk.theirs_branch
                    ));
                    if !hunk.raw_lines.is_empty() {
                        for line in hunk.raw_lines.iter().take(15) {
                            lines.push(line.clone());
                        }
                    } else {
                        lines.push(format!("<<<<<<< {}", hunk.ours_branch));
                        for line in hunk.ours_content.iter().take(4) {
                            lines.push(format!("  {}", line));
                        }
                        if hunk.ours_content.len() > 4 {
                            lines.push("  ...".to_string());
                        }
                        lines.push("=======".to_string());
                        for line in hunk.theirs_content.iter().take(4) {
                            lines.push(format!("  {}", line));
                        }
                        if hunk.theirs_content.len() > 4 {
                            lines.push("  ...".to_string());
                        }
                        lines.push(format!(">>>>>>> {}", hunk.theirs_branch));
                    }
                    preview_count += 1;
                }
            }
        }

        let wt = &self.working_tree;
        lines.push(format!(
            "STAGED: +{} ~{} -{} R{} | UNSTAGED: ~{} -{} | UNTRACKED: {}",
            wt.staged_new, wt.staged_modified, wt.staged_deleted, wt.staged_renamed,
            wt.unstaged_modified, wt.unstaged_deleted, wt.untracked
        ));

        if !wt.staged_files.is_empty() {
            let file_list: Vec<String> = wt.staged_files.iter().take(20).map(|f| format!("\"{}\"", f)).collect();
            lines.push(format!("STAGED_FILES: [{}]", file_list.join(", ")));
        }

        if !wt.unstaged_files.is_empty() {
            let file_list: Vec<String> = wt.unstaged_files.iter().take(20).map(|f| format!("\"{}\"", f)).collect();
            lines.push(format!("UNSTAGED_FILES: [{}]", file_list.join(", ")));
        }

        if !wt.untracked_files.is_empty() {
            let file_list: Vec<String> = wt.untracked_files.iter().take(20).map(|f| format!("\"{}\"", f)).collect();
            lines.push(format!("UNTRACKED_FILES: [{}]", file_list.join(", ")));
        }

        if let Some(ref tracking) = self.tracking {
            lines.push(format!(
                "TRACKING: {} (ahead {}, behind {})",
                tracking.upstream, tracking.ahead, tracking.behind
            ));
        }

        if self.stash_count > 0 {
            lines.push(format!("STASHES: {}", self.stash_count));
        }

        if let Some(ref rollback) = self.safe_rollback_ref {
            lines.push(format!("SAFE_ROLLBACK_TARGET: {rollback}"));
        }

        if self.is_shallow {
            lines.push("SHALLOW_CLONE: true (history is truncated)".to_string());
        }

        if !self.remotes.is_empty() {
            let remote_strs: Vec<String> = self.remotes.iter().map(|r| {
                format!("{}:{}", r.name, r.fetch_url.as_deref().unwrap_or("none"))
            }).collect();
            lines.push(format!("REMOTES: [{}]", remote_strs.join(", ")));
        }

        if !self.submodules.is_empty() {
            let uninit = self.submodules.iter().filter(|s| !s.is_initialized).count();
            let dirty = self.submodules.iter().filter(|s| s.is_dirty).count();
            lines.push(format!("SUBMODULES: {} total ({} uninitialized, {} dirty)", self.submodules.len(), uninit, dirty));
        }

        if self.worktrees.len() > 1 {
            lines.push(format!("WORKTREES: {} active linked worktrees", self.worktrees.len()));
        }

        if !self.large_files.is_empty() {
            let file_names: Vec<String> = self.large_files.iter().map(|f| format!("{} ({}MB)", f.path, f.size_bytes / 1_000_000)).collect();
            lines.push(format!("LARGE_FILES_STAGED: [{}]", file_names.join(", ")));
        }

        if let Some(ref gm) = self.graph_metrics
            && gm.has_wip_commits {
                lines.push("GRAPH_SIGNAL: WIP/fixup commits detected in recent history".to_string());
            }

        // Append incoming commits from upstream or ongoing rebase/merge
        if !self.incoming_commits.is_empty() {
            lines.push("INCOMING_COMMITS:".to_string());
            for c in self.incoming_commits.iter().take(5) {
                let decorations = if c.decorations.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", c.decorations.join(", "))
                };
                lines.push(format!("  {} {}{}", c.sha_short, c.message_oneline, decorations));
            }
        }

        // Append recent commits (compact)
        if !self.recent_commits.is_empty() {
            lines.push("RECENT_COMMITS:".to_string());
            for c in self.recent_commits.iter().take(5) {
                let decorations = if c.decorations.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", c.decorations.join(", "))
                };
                lines.push(format!("  {} {}{}", c.sha_short, c.message_oneline, decorations));
            }
        }

        // Append reflog (compact, only if relevant)
        if self.ongoing_operation.is_some() && !self.recent_reflog.is_empty() {
            lines.push("REFLOG:".to_string());
            for r in self.recent_reflog.iter().take(5) {
                lines.push(format!("  {}: {} {}", r.index, r.sha_short, r.message));
            }
        }

        lines.join("\n")
    }

    /// Render the fact sheet within an approximate character budget so oversized enterprise
    /// repositories never overflow the local model context window.
    pub fn to_fact_sheet_bounded(&self, max_chars: usize) -> String {
        let full = self.to_fact_sheet();
        if full.len() <= max_chars {
            return full;
        }
        // Progressively trim optional/high-volume lists rather than slicing mid-token
        let mut trimmed = self.clone();
        trimmed.branches.truncate(8);
        trimmed.recent_commits.truncate(3);
        trimmed.incoming_commits.truncate(3);
        let pass1 = trimmed.to_fact_sheet();
        if pass1.len() <= max_chars {
            return pass1;
        }
        trimmed.working_tree.staged_files.truncate(8);
        trimmed.working_tree.unstaged_files.truncate(8);
        trimmed.working_tree.untracked_files.truncate(8);
        let pass2 = trimmed.to_fact_sheet();
        if pass2.len() <= max_chars {
            return pass2;
        }
        pass2.chars().take(max_chars).collect()
    }

    /// Render an expanded fact sheet for escalated backends (up to 80 lines per hunk
    /// across all active conflicts, up to 50 branches/files, up to 20 incoming/recent commits),
    /// bounded cleanly to `max_chars`.
    pub fn to_fact_sheet_expanded(&self, max_chars: usize) -> String {
        let full = self.render_expanded(50, 80, 50, 20, 20);
        if full.len() <= max_chars {
            return full;
        }
        let pass1 = self.render_expanded(25, 40, 25, 10, 10);
        if pass1.len() <= max_chars {
            return pass1;
        }
        let pass2 = self.render_expanded(12, 20, 12, 5, 5);
        if pass2.len() <= max_chars {
            return pass2;
        }
        pass2.chars().take(max_chars).collect()
    }

    fn render_expanded(
        &self,
        branch_cap: usize,
        hunk_line_cap: usize,
        file_cap: usize,
        incoming_cap: usize,
        recent_cap: usize,
    ) -> String {
        let mut lines = Vec::with_capacity(32);

        lines.push("[REPO_STATE]".to_string());
        lines.push(format!("HEAD: {}", self.head));

        if !self.branches.is_empty() {
            let branch_list: Vec<String> = self
                .branches
                .iter()
                .take(branch_cap)
                .map(|b| format!("\"{}\"", b))
                .collect();
            lines.push(format!("BRANCHES: [{}]", branch_list.join(", ")));
        }

        if let Some(ref op) = self.ongoing_operation {
            lines.push(format!("ONGOING_OP: {op}"));
        } else {
            lines.push("ONGOING_OP: NONE".to_string());
        }

        if self.conflicts.is_empty() {
            lines.push("CONFLICTS: NONE".to_string());
        } else {
            let conflict_list: Vec<String> = self
                .conflicts
                .iter()
                .map(|c| format!("\"{}\" ({})", c.path, c.conflict_type))
                .collect();
            lines.push(format!("CONFLICTS: [{}]", conflict_list.join(", ")));

            lines.push("CONFLICT_HUNKS:".to_string());
            for c in &self.conflicts {
                let hunks_to_render: Vec<&ConflictHunk> = if !c.hunks.is_empty() {
                    c.hunks.iter().collect()
                } else if let Some(ref primary) = c.primary_hunk {
                    vec![primary]
                } else {
                    Vec::new()
                };

                for (idx, hunk) in hunks_to_render.iter().enumerate() {
                    lines.push(format!(
                        "CONFLICT_PREVIEW for \"{}\" hunk {} (ours<{}> vs theirs<{}>):",
                        hunk.file_path,
                        idx + 1,
                        hunk.ours_branch,
                        hunk.theirs_branch
                    ));
                    if !hunk.raw_lines.is_empty() {
                        for line in hunk.raw_lines.iter().take(hunk_line_cap) {
                            lines.push(line.clone());
                        }
                    } else {
                        lines.push(format!("<<<<<<< {}", hunk.ours_branch));
                        for line in hunk.ours_content.iter().take(hunk_line_cap) {
                            lines.push(format!("  {}", line));
                        }
                        if hunk.ours_content.len() > hunk_line_cap {
                            lines.push("  ...".to_string());
                        }
                        lines.push("=======".to_string());
                        for line in hunk.theirs_content.iter().take(hunk_line_cap) {
                            lines.push(format!("  {}", line));
                        }
                        if hunk.theirs_content.len() > hunk_line_cap {
                            lines.push("  ...".to_string());
                        }
                        lines.push(format!(">>>>>>> {}", hunk.theirs_branch));
                    }
                }
            }
        }

        let wt = &self.working_tree;
        lines.push(format!(
            "STAGED: +{} ~{} -{} R{} | UNSTAGED: ~{} -{} | UNTRACKED: {}",
            wt.staged_new,
            wt.staged_modified,
            wt.staged_deleted,
            wt.staged_renamed,
            wt.unstaged_modified,
            wt.unstaged_deleted,
            wt.untracked
        ));

        if !wt.staged_files.is_empty() {
            let file_list: Vec<String> = wt
                .staged_files
                .iter()
                .take(file_cap)
                .map(|f| format!("\"{}\"", f))
                .collect();
            lines.push(format!("STAGED_FILES: [{}]", file_list.join(", ")));
        }

        if !wt.unstaged_files.is_empty() {
            let file_list: Vec<String> = wt
                .unstaged_files
                .iter()
                .take(file_cap)
                .map(|f| format!("\"{}\"", f))
                .collect();
            lines.push(format!("UNSTAGED_FILES: [{}]", file_list.join(", ")));
        }

        if !wt.untracked_files.is_empty() {
            let file_list: Vec<String> = wt
                .untracked_files
                .iter()
                .take(file_cap)
                .map(|f| format!("\"{}\"", f))
                .collect();
            lines.push(format!("UNTRACKED_FILES: [{}]", file_list.join(", ")));
        }

        if let Some(ref tracking) = self.tracking {
            lines.push(format!(
                "TRACKING: {} (ahead {}, behind {})",
                tracking.upstream, tracking.ahead, tracking.behind
            ));
        }

        if self.stash_count > 0 {
            lines.push(format!("STASHES: {}", self.stash_count));
        }

        if let Some(ref rollback) = self.safe_rollback_ref {
            lines.push(format!("SAFE_ROLLBACK_TARGET: {rollback}"));
        }

        if self.is_shallow {
            lines.push("SHALLOW_CLONE: true (history is truncated)".to_string());
        }

        if !self.remotes.is_empty() {
            let remote_strs: Vec<String> = self
                .remotes
                .iter()
                .map(|r| format!("{}:{}", r.name, r.fetch_url.as_deref().unwrap_or("none")))
                .collect();
            lines.push(format!("REMOTES: [{}]", remote_strs.join(", ")));
        }

        if !self.submodules.is_empty() {
            let uninit = self
                .submodules
                .iter()
                .filter(|s| !s.is_initialized)
                .count();
            let dirty = self.submodules.iter().filter(|s| s.is_dirty).count();
            lines.push(format!(
                "SUBMODULES: {} total ({} uninitialized, {} dirty)",
                self.submodules.len(),
                uninit,
                dirty
            ));
        }

        if self.worktrees.len() > 1 {
            lines.push(format!(
                "WORKTREES: {} active linked worktrees",
                self.worktrees.len()
            ));
        }

        if !self.large_files.is_empty() {
            let file_names: Vec<String> = self
                .large_files
                .iter()
                .map(|f| format!("{} ({}MB)", f.path, f.size_bytes / 1_000_000))
                .collect();
            lines.push(format!("LARGE_FILES_STAGED: [{}]", file_names.join(", ")));
        }

        if let Some(ref gm) = self.graph_metrics
            && gm.has_wip_commits
        {
            lines.push("GRAPH_SIGNAL: WIP/fixup commits detected in recent history".to_string());
        }

        if !self.incoming_commits.is_empty() {
            lines.push("INCOMING_COMMITS:".to_string());
            for c in self.incoming_commits.iter().take(incoming_cap) {
                let decorations = if c.decorations.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", c.decorations.join(", "))
                };
                lines.push(format!("  {} {}{}", c.sha_short, c.message_oneline, decorations));
            }
        }

        if !self.recent_commits.is_empty() {
            lines.push("RECENT_COMMITS:".to_string());
            for c in self.recent_commits.iter().take(recent_cap) {
                let decorations = if c.decorations.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", c.decorations.join(", "))
                };
                lines.push(format!("  {} {}{}", c.sha_short, c.message_oneline, decorations));
            }
        }

        if self.ongoing_operation.is_some() && !self.recent_reflog.is_empty() {
            lines.push("REFLOG:".to_string());
            for r in self.recent_reflog.iter().take(10) {
                lines.push(format!("  {}: {} {}", r.index, r.sha_short, r.message));
            }
        }

        lines.join("\n")
    }
}

impl Default for TsugiConfig {
    fn default() -> Self {
        Self {
            primary_model_path: None,
            fallback_model_path: None,
            max_context_tokens: 2048,
            max_generation_tokens: 512,
            // 1.2 GB in bytes
            fallback_memory_threshold_bytes: 1_200_000_000,
            require_confirmation_for_dangerous: true,
            auto_snapshot: true,
            grammar_path: None,
            n_threads: optimal_cpu_threads(),
            prompt_lookup_decoding: true,
            llama_server_url: None,
            llama_cli_path: None,
            llama_server_path: None,
            use_few_shot_examples: false,
            openai_api_base: None,
            openai_model: None,
            openai_api_key_env: None,
            conflict_verify_cmd: None,
            agentic_step_mode: true,
            max_agent_steps: default_max_agent_steps(),
            allow_protected_branch_rewrite: false,
            protected_branches: default_protected_branches(),
            daemon_idle_timeout_secs: default_daemon_idle_timeout_secs(),
            daemon_port: default_daemon_port(),
            enable_kv_cache_quant: true,
            merge_api_base: None,
            merge_model: None,
            merge_api_key: None,
            merge_api_key_env: None,
            merge_protocol: None,
            openai_protocol: None,
            escalate_semantic_conflicts: true,
            escalate_multi_file_merges: true,
            escalate_failed_repairs: true,
            escalation_fallback_to_local: true,
            escalated_context_tokens: default_escalated_context_tokens(),
            escalated_generation_tokens: default_escalated_generation_tokens(),
            escalated_max_agent_steps: default_escalated_max_agent_steps(),
            max_repair_iterations: default_max_repair_iterations(),
            auto_detect_verify_cmd: true,
            allow_escalated_file_edits: false,
        }
    }
}

/// Detect physical CPU cores for optimal CPU inference without hyperthread contention.
pub fn optimal_cpu_threads() -> usize {
    let sys = sysinfo::System::new();
    sys.physical_core_count()
        .filter(|&c| c > 0)
        .or_else(|| std::thread::available_parallelism().ok().map(|p| p.get()))
        .unwrap_or(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_legacy_config_serde_backwards_compatibility() {
        let legacy_json = r#"{
            "primary_model_path": null,
            "fallback_model_path": null,
            "max_context_tokens": 2048,
            "max_generation_tokens": 512,
            "fallback_memory_threshold_bytes": 1200000000,
            "require_confirmation_for_dangerous": true,
            "auto_snapshot": true,
            "grammar_path": null,
            "n_threads": 4,
            "prompt_lookup_decoding": true
        }"#;

        let cfg: TsugiConfig =
            serde_json::from_str(legacy_json).expect("legacy config should deserialize cleanly");
        assert_eq!(cfg.max_context_tokens, 2048);
        assert_eq!(cfg.max_repair_iterations, 3);
        assert!(cfg.auto_detect_verify_cmd);
        assert!(!cfg.allow_escalated_file_edits);
        assert!(cfg.escalation_fallback_to_local);
        assert!(cfg.escalate_semantic_conflicts);
        assert!(cfg.escalate_multi_file_merges);
        assert!(cfg.escalate_failed_repairs);
        assert_eq!(cfg.escalated_context_tokens, 32768);
        assert_eq!(cfg.escalated_generation_tokens, 4096);
        assert_eq!(cfg.escalated_max_agent_steps, 12);
        assert!(cfg.merge_api_base.is_none());
        assert!(cfg.merge_api_key.is_none());
        assert!(cfg.merge_protocol.is_none());
    }

    #[test]
    fn test_tsugi_config_debug_redacts_merge_api_key() {
        let mut cfg = TsugiConfig {
            merge_api_key: Some("sk-super-secret-value-12345".to_string()),
            ..Default::default()
        };
        let debug_str = format!("{cfg:?}");
        assert!(debug_str.contains("[REDACTED]"));
        assert!(!debug_str.contains("sk-super-secret-value-12345"));

        cfg.merge_api_key = None;
        let debug_none = format!("{cfg:?}");
        assert!(debug_none.contains("merge_api_key: None"));
    }

    #[test]
    fn test_escalated_endpoint_debug_redacts_inline_api_key() {
        let mut ep = EscalatedEndpoint {
            base_url: "https://api.openai.com/v1".to_string(),
            model: "gpt-4o".to_string(),
            protocol: BackendProtocol::OpenAiCompatible,
            api_key_env: None,
            inline_api_key: Some("sk-endpoint-secret-98765".to_string()),
            context_tokens: 32768,
            generation_tokens: 4096,
            max_agent_steps: 12,
            source_is_merge_config: true,
        };
        let debug_str = format!("{ep:?}");
        assert!(debug_str.contains("[REDACTED]"));
        assert!(!debug_str.contains("sk-endpoint-secret-98765"));

        ep.inline_api_key = None;
        let debug_none = format!("{ep:?}");
        assert!(debug_none.contains("inline_api_key: None"));
    }

    #[test]
    fn test_clamp_repair_iterations_range() {
        assert_eq!(clamp_repair_iterations(0), 2);
        assert_eq!(clamp_repair_iterations(1), 2);
        assert_eq!(clamp_repair_iterations(2), 2);
        assert_eq!(clamp_repair_iterations(3), 3);
        assert_eq!(clamp_repair_iterations(4), 4);
        assert_eq!(clamp_repair_iterations(99), 4);
    }

    #[test]
    fn test_to_fact_sheet_expanded_includes_all_conflicts_and_more_lines() {
        let mut conflicts = Vec::new();
        for i in 0..7 {
            let raw_lines: Vec<String> = (0..50).map(|l| format!("line_{i}_{l}")).collect();
            conflicts.push(ConflictEntry {
                path: format!("src/file_{i}.rs"),
                conflict_type: ConflictType::BothModified,
                primary_hunk: Some(ConflictHunk {
                    file_path: format!("src/file_{i}.rs"),
                    ours_branch: "HEAD".to_string(),
                    theirs_branch: "feat".to_string(),
                    ours_content: vec![],
                    theirs_content: vec![],
                    raw_lines,
                    total_lines: 50,
                }),
                hunks: vec![],
            });
        }

        let branches: Vec<String> = (0..35).map(|i| format!("branch_{i}")).collect();
        let state = RepoState {
            repo_root: PathBuf::from("."),
            head: HeadState::Attached {
                branch: "main".to_string(),
                commit_sha: "abcdef1234567".to_string(),
            },
            ongoing_operation: None,
            conflicts,
            working_tree: WorkingTreeSummary::default(),
            recent_commits: vec![],
            recent_reflog: vec![],
            tracking: None,
            stash_count: 0,
            has_submodules: false,
            safe_rollback_ref: None,
            worktrees: vec![],
            remotes: vec![],
            submodules: vec![],
            is_shallow: false,
            large_files: vec![],
            installed_hooks: vec![],
            graph_metrics: None,
            incoming_commits: vec![],
            branches,
        };

        let compact = state.to_fact_sheet();
        assert!(!compact.contains("src/file_6.rs\" hunk") && !compact.contains("CONFLICT_PREVIEW for \"src/file_6.rs\""));
        assert!(!compact.contains("line_0_30"));
        assert!(!compact.contains("branch_30"));

        let expanded = state.to_fact_sheet_expanded(32_000);
        assert!(expanded.contains("src/file_6.rs"));
        assert!(expanded.contains("line_0_49"));
        assert!(expanded.contains("branch_34"));
    }

    #[test]
    fn test_read_only_tool_call_display_label() {
        assert_eq!(
            ReadOnlyToolCall::ReadFile {
                path: "src/lib.rs".to_string(),
                start: Some(1),
                end: Some(40),
            }
            .display_label(),
            "read_file(src/lib.rs, 1..40)"
        );
        assert_eq!(
            ReadOnlyToolCall::ReadFile {
                path: "src/lib.rs".to_string(),
                start: Some(10),
                end: None,
            }
            .display_label(),
            "read_file(src/lib.rs, 10..)"
        );
        assert_eq!(
            ReadOnlyToolCall::ReadFile {
                path: "src/lib.rs".to_string(),
                start: None,
                end: Some(20),
            }
            .display_label(),
            "read_file(src/lib.rs, 1..20)"
        );
        assert_eq!(
            ReadOnlyToolCall::ReadFile {
                path: "src/lib.rs".to_string(),
                start: None,
                end: None,
            }
            .display_label(),
            "read_file(src/lib.rs)"
        );
        assert_eq!(
            ReadOnlyToolCall::SearchCode {
                query: "compute".to_string(),
                path: None,
            }
            .display_label(),
            "search_code(\"compute\")"
        );
        assert_eq!(
            ReadOnlyToolCall::SearchCode {
                query: "compute".to_string(),
                path: Some("crates/tsugi-core".to_string()),
            }
            .display_label(),
            "search_code(\"compute\", crates/tsugi-core)"
        );
        assert_eq!(
            ReadOnlyToolCall::GitShowCommit {
                sha: "HEAD~1".to_string(),
                path: Some("src/lib.rs".to_string()),
            }
            .display_label(),
            "git_show_commit(HEAD~1, src/lib.rs)"
        );
        assert_eq!(
            ReadOnlyToolCall::GitShowCommit {
                sha: "abc1234".to_string(),
                path: None,
            }
            .display_label(),
            "git_show_commit(abc1234)"
        );
        assert_eq!(
            ReadOnlyToolCall::ListAllConflicts.display_label(),
            "list_all_conflicts()"
        );
    }

    #[test]
    fn test_resolve_inference_budgets_all_regimes() {
        // Regime 1: Compact CPU 1.5B defaults
        let cfg_default = TsugiConfig::default();
        assert!(!is_stronger_local_model(&cfg_default));
        let b_cpu = resolve_inference_budgets(&InferenceRoute::Local1_5B, &cfg_default);
        assert_eq!(b_cpu.context_tokens, 2048);
        assert_eq!(b_cpu.plan_generation_tokens, 384);
        assert_eq!(b_cpu.merge_generation_tokens, 512);
        assert_eq!(b_cpu.split_generation_tokens, 768);
        assert_eq!(b_cpu.explain_generation_tokens, 256);
        assert_eq!(b_cpu.max_agent_steps, 4);
        assert_eq!(b_cpu.max_recovery_steps, 3);
        assert_eq!(b_cpu.fact_sheet_char_limit, 4500);
        assert_eq!(b_cpu.explain_fact_sheet_char_limit, 2000);
        assert_eq!(b_cpu.inspect_char_limit, 1200);
        assert_eq!(b_cpu.history_limit, 3);
        assert_eq!(b_cpu.observation_limit, 5);
        assert_eq!(b_cpu.hunk_context_lines, 15);
        assert_eq!(b_cpu.hunk_snippet_char_limit, 1200);
        assert_eq!(b_cpu.split_max_files, 30);
        assert_eq!(b_cpu.split_prompt_char_limit, 3600);
        assert_eq!(b_cpu.split_preview_lines, 2);
        assert!(!b_cpu.use_expanded_fact_sheet);

        // Regime 2: Stronger local model (max_context_tokens > 4096)
        let cfg_strong = TsugiConfig {
            max_context_tokens: 16_384,
            max_generation_tokens: 2048,
            max_agent_steps: 8,
            ..Default::default()
        };
        assert!(is_stronger_local_model(&cfg_strong));
        let b_strong = resolve_inference_budgets(&InferenceRoute::Local1_5B, &cfg_strong);
        assert_eq!(b_strong.context_tokens, 16_384);
        assert_eq!(b_strong.plan_generation_tokens, 2048);
        assert_eq!(b_strong.merge_generation_tokens, 2048);
        assert_eq!(b_strong.split_generation_tokens, 2048);
        assert_eq!(b_strong.explain_generation_tokens, 1024);
        assert_eq!(b_strong.max_agent_steps, 8);
        assert_eq!(b_strong.max_recovery_steps, 6);
        assert_eq!(b_strong.fact_sheet_char_limit, 32_000);
        assert_eq!(b_strong.explain_fact_sheet_char_limit, 16_000);
        assert_eq!(b_strong.inspect_char_limit, 8_192);
        assert_eq!(b_strong.history_limit, 6);
        assert_eq!(b_strong.observation_limit, 10);
        assert_eq!(b_strong.hunk_context_lines, 35);
        assert_eq!(b_strong.hunk_snippet_char_limit, 3_000);
        assert_eq!(b_strong.split_max_files, 60);
        assert_eq!(b_strong.split_prompt_char_limit, 24_000);
        assert_eq!(b_strong.split_preview_lines, 8);
        assert!(b_strong.use_expanded_fact_sheet);

        // Regime 2 boundary at 6144 (< 8192) keeps use_expanded_fact_sheet = false
        let cfg_mid = TsugiConfig {
            max_context_tokens: 6144,
            ..Default::default()
        };
        let b_mid = resolve_inference_budgets(&InferenceRoute::Local1_5B, &cfg_mid);
        assert!(!b_mid.use_expanded_fact_sheet);

        // Regime 3: Escalated API / remote endpoint
        let ep = EscalatedEndpoint {
            base_url: "https://api.openai.com/v1".to_string(),
            model: "gpt-4o".to_string(),
            protocol: BackendProtocol::OpenAiCompatible,
            api_key_env: None,
            inline_api_key: None,
            context_tokens: 32_768,
            generation_tokens: 4_096,
            max_agent_steps: 12,
            source_is_merge_config: true,
        };
        let b_esc = resolve_inference_budgets(&InferenceRoute::Escalated(ep), &cfg_default);
        assert_eq!(b_esc.context_tokens, 32_768);
        assert_eq!(b_esc.plan_generation_tokens, 4_096);
        assert_eq!(b_esc.merge_generation_tokens, 4_096);
        assert_eq!(b_esc.split_generation_tokens, 4_096);
        assert_eq!(b_esc.explain_generation_tokens, 4_096);
        assert_eq!(b_esc.max_agent_steps, 12);
        assert_eq!(b_esc.max_recovery_steps, 8);
        assert_eq!(b_esc.fact_sheet_char_limit, 32_768);
        assert_eq!(b_esc.explain_fact_sheet_char_limit, 32_768);
        assert_eq!(b_esc.inspect_char_limit, 16_384);
        assert_eq!(b_esc.history_limit, 10);
        assert_eq!(b_esc.observation_limit, 16);
        assert_eq!(b_esc.hunk_context_lines, 60);
        assert_eq!(b_esc.hunk_snippet_char_limit, 8_192);
        assert_eq!(b_esc.whole_file_escalation_max_chars, 24_576);
        assert_eq!(b_esc.verify_tail_char_limit, 12_288);
        assert_eq!(b_esc.split_max_files, 100);
        assert_eq!(b_esc.split_prompt_char_limit, 28_672);
        assert_eq!(b_esc.split_preview_lines, 25);
        assert!(b_esc.use_expanded_fact_sheet);
    }
}
