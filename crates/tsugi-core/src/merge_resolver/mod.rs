//! # 3-Way Semantic Conflict Resolver
//!
//! Synthesizes clean, marker-free conflict resolutions using index stage blobs
//! (`:1:` ancestor base, `:2:` ours, `:3:` theirs), hunk-level splicing for large files,
//! optional verification hooks, and atomic rollback protection.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use tracing::{debug, info, warn};

use crate::backend_client::{
    self, RepairToolAction, StructuredMergeResult, ToolTurnMessage, select_inference_route,
};
use crate::engine::{format_chatml_prompt, query_llm_with_messages};
use crate::executor::{self, CaptureMode, ProcessSpec};
use crate::guardrail;
use crate::probe::read_conflict_stage_blobs;
use crate::read_tools;
use crate::safety_vault::SafetyVault;
use crate::types::{
    ConflictEntry, ConflictType, EscalatedEndpoint, EscalationTaskKind, ExecutionStep,
    InferenceRoute, MergeSynthesis, PlanSource, ReadOnlyToolCall, RepoState, ResolutionPlan,
    RiskTier, SnapshotRecord, TsugiConfig, TsugiError, resolve_inference_budgets,
};

const MERGE_SYSTEM_PROMPT: &str = r#"You are tsugi, an enterprise-grade 3-way Git merge conflict resolver.
You receive a conflicted hunk with surrounding file context, optional ancestor/ours/theirs snippets, and commit context.
Synthesize the exact merged replacement lines for the conflicted region so both intents work together cleanly.

Rules:
1. Output strict JSON: {"rationale": "<short explanation>", "resolved_code": "<exact merged lines without conflict markers>", "confidence": 0.9}
2. NEVER include `<<<<<<<`, `|||||||`, `=======`, or `>>>>>>>` markers in `resolved_code`.
3. Preserve surrounding indentation and syntax. Do not invent unrelated code."#;

use crate::conflict_facts::ConflictSpan;
pub use crate::conflict_facts::{
    contains_conflict_markers, is_generated_lockfile, parse_conflict_spans,
};

#[derive(Debug, Deserialize)]
struct MergeLlmJson {
    rationale: String,
    resolved_code: String,
    #[serde(default)]
    confidence: Option<f64>,
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let clipped: String = text.chars().take(max_chars).collect();
    format!("{clipped}\n... (truncated)")
}

mod batch_tx;
mod deterministic;
mod synthesis;
mod verify_and_lockfile;

pub use batch_tx::{
    BatchTransactionOutcome, apply_verify_and_repair_batch, resolve_and_verify_batch,
    run_batch_conflict_transaction,
};
pub(crate) use batch_tx::{EDIT_REPAIR_MAX_TOOL_TURNS, execute_repair_tool_action};
pub use deterministic::try_resolve_file_deterministically;
pub use synthesis::{
    apply_resolved_file, format_conflict_diff_preview, synthesize_batch_conflicts,
    synthesize_conflict_resolution,
};
pub use verify_and_lockfile::{
    BatchMergeResult, BatchSynthesisPlan, LockfileOutcome, MAX_TARGETED_VERIFICATIONS,
    VerificationPlan, VerificationSource, VerificationTarget, VerifyOutcome,
    detect_repo_verification, detect_targeted_verifications, format_verification_target_label,
    format_verification_targets_summary, run_verification_targets,
};

#[allow(unused_imports)]
use batch_tx::*;
#[allow(unused_imports)]
use deterministic::*;
#[allow(unused_imports)]
use synthesis::*;
#[allow(unused_imports)]
use verify_and_lockfile::*;

#[cfg(test)]
mod tests;
