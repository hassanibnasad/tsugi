//! # Layer 3: LLM Inference Engine
//!
//! Wraps local GGUF model inference for Git resolution planning. The engine:
//!
//! 1. Checks available system memory via `sysinfo` to select the model tier
//!    (primary Qwen2.5-Coder-1.5B or fallback Qwen3-0.6B).
//! 2. Constructs a compact prompt from the [`RepoState`] fact sheet + user intent.
//! 3. Invokes `llama-cli` (from the llama.cpp release) with GBNF grammar constraints
//!    to force structured JSON output.
//! 4. Parses the constrained output into a [`ResolutionPlan`].
//!
//! ## Architecture Decision: Process-Based Inference
//!
//! We invoke `llama-cli` as a subprocess rather than linking llama.cpp via FFI.
//! This provides several enterprise-grade advantages:
//! - **Zero-idle RAM**: The model process exits after inference, returning 100%
//!   of RAM to the system. No background daemon.
//! - **Crash isolation**: A segfault in the C++ inference engine cannot bring
//!   down the Rust CLI.
//! - **Easy model updates**: Users swap GGUF files without recompiling.
//! - **mmap by default**: `llama-cli` memory-maps the GGUF file, so the OS
//!   kernel manages page-in/eviction automatically.
//!
//! When the Rust `llama-cpp-2` crate stabilizes its GBNF API, we can add an
//! in-process FFI backend behind the same [`InferenceEngine`] trait.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};

use serde::Deserialize;
use sysinfo::System;
use tracing::{debug, info, warn};

use crate::types::{
    AgentDecision, AgentObservation, ChangedFile, ClarificationContext,
    EscalatedEndpoint, EscalationTaskKind, ExecutionStep, InferenceRoute, ModelTier, PlanSource,
    ProposedCommit, RepoState, ResolutionPlan, RiskTier, SessionTurn, SplitCommitPlan,
    TsugiConfig, TsugiError, resolve_inference_budgets,
};

// ─────────────────────────────────────────────────────────────────────────────
// Public API & InferenceBackend Seam
// ─────────────────────────────────────────────────────────────────────────────

/// Seam defining model inference for resolution planning.
///
/// Implementations adapt physical inference vehicles (local llama-cli subprocess,
/// local HTTP llama-server, in-process FFI, or in-memory fakes) behind a common interface.
pub trait InferenceBackend: Send + Sync {
    /// Check whether this inference backend is ready to produce plans.
    fn is_ready(&self, config: &TsugiConfig) -> bool;

    /// Check whether this inference backend is ready for a specific task kind.
    fn is_ready_for_task(&self, _task: EscalationTaskKind, config: &TsugiConfig) -> bool {
        self.is_ready(config)
    }

    /// Resolve routing and runtime budgets for a task behind the `InferenceBackend` seam.
    fn budgets_for_task(
        &self,
        task: EscalationTaskKind,
        state: &RepoState,
        config: &TsugiConfig,
    ) -> crate::types::InferenceBudgets {
        let route = crate::backend_client::select_inference_route(task, state, config);
        resolve_inference_budgets(&route, config)
    }

    /// Explain a Git command behind the `InferenceBackend` seam.
    fn explain(
        &self,
        cmd: &str,
        state: Option<&RepoState>,
        config: &TsugiConfig,
    ) -> Result<String, TsugiError> {
        crate::explain::explain_command(cmd, state, config)
    }

    /// Explain a Git command behind the `InferenceBackend` seam, invoking `on_delta`
    /// incrementally as tokens arrive (or once when falling back to buffered output).
    fn explain_streaming(
        &self,
        cmd: &str,
        state: Option<&RepoState>,
        config: &TsugiConfig,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<String, TsugiError> {
        let full = self.explain(cmd, state, config)?;
        if !full.is_empty() {
            on_delta(&full);
        }
        Ok(full)
    }

    /// Generate a resolution plan given the fact sheet and user intent.
    fn generate_plan(
        &self,
        state: &RepoState,
        user_intent: &str,
        config: &TsugiConfig,
    ) -> Result<ResolutionPlan, TsugiError>;

    /// Generate a resolution plan given state, intent, and previous conversation turns.
    #[deprecated(note = "Implement or call `next_agent_step_for_task` instead")]
    fn generate_plan_with_history(
        &self,
        state: &RepoState,
        user_intent: &str,
        _history: &[SessionTurn],
        config: &TsugiConfig,
    ) -> Result<ResolutionPlan, TsugiError> {
        self.generate_plan(state, user_intent, config)
    }

    /// Generate a resolution plan given state, intent, gathered inspection observations, and history.
    #[deprecated(note = "Implement or call `next_agent_step_for_task` instead")]
    #[allow(deprecated)]
    fn generate_plan_with_context(
        &self,
        state: &RepoState,
        user_intent: &str,
        _observations: &[AgentObservation],
        history: &[SessionTurn],
        config: &TsugiConfig,
    ) -> Result<ResolutionPlan, TsugiError> {
        self.generate_plan_with_history(state, user_intent, history, config)
    }

    /// Generate a resolution plan with observations, history, and resolved clarification context.
    #[deprecated(note = "Implement or call `next_agent_step_for_task` instead")]
    #[allow(deprecated)]
    fn generate_plan_with_context_and_clarification(
        &self,
        state: &RepoState,
        user_intent: &str,
        observations: &[AgentObservation],
        history: &[SessionTurn],
        _clarification: Option<&ClarificationContext>,
        config: &TsugiConfig,
    ) -> Result<ResolutionPlan, TsugiError> {
        self.generate_plan_with_context(state, user_intent, observations, history, config)
    }

    /// Perform one bounded agentic reasoning step (`INSPECT`, `RESOLVE_CONFLICT`,
    /// `ASK_CLARIFICATION`, `REPLY`, or final `PLAN`), given accumulated read-only observations.
    #[deprecated(note = "Implement or call `next_agent_step_for_task` instead")]
    #[allow(deprecated)]
    fn next_agent_step(
        &self,
        state: &RepoState,
        user_intent: &str,
        _observations: &[AgentObservation],
        history: &[SessionTurn],
        config: &TsugiConfig,
    ) -> Result<AgentDecision, TsugiError> {
        let plan = self.generate_plan_with_history(state, user_intent, history, config)?;
        Ok(AgentDecision::Plan(plan))
    }

    /// Perform one bounded agentic reasoning step with optional clarification Q&A context
    /// and explicit control over whether `ASK_CLARIFICATION` is permitted.
    #[deprecated(note = "Implement or call `next_agent_step_for_task` instead")]
    #[allow(clippy::too_many_arguments, deprecated)]
    fn next_agent_step_with_options(
        &self,
        state: &RepoState,
        user_intent: &str,
        observations: &[AgentObservation],
        history: &[SessionTurn],
        _clarification: Option<&ClarificationContext>,
        _allow_clarification: bool,
        config: &TsugiConfig,
    ) -> Result<AgentDecision, TsugiError> {
        self.next_agent_step(state, user_intent, observations, history, config)
    }

    /// Perform one bounded agentic reasoning step for a specific [`EscalationTaskKind`].
    #[allow(clippy::too_many_arguments, deprecated)]
    fn next_agent_step_for_task(
        &self,
        state: &RepoState,
        user_intent: &str,
        observations: &[AgentObservation],
        history: &[SessionTurn],
        clarification: Option<&ClarificationContext>,
        allow_clarification: bool,
        _task: EscalationTaskKind,
        config: &TsugiConfig,
    ) -> Result<AgentDecision, TsugiError> {
        self.next_agent_step_with_options(
            state,
            user_intent,
            observations,
            history,
            clarification,
            allow_clarification,
            config,
        )
    }

    /// Cluster uncommitted working-tree changes into logical, atomic Conventional Commits.
    fn split_changes(
        &self,
        files: &[ChangedFile],
        config: &TsugiConfig,
    ) -> Result<SplitCommitPlan, TsugiError> {
        crate::split_inference::split_with_llm(files, config)
    }
}

/// Production inference adapter wrapping local `llama-cli`, `llama-server`, and optional
/// OpenAI-compatible HTTP endpoints.
#[derive(Debug, Default, Clone)]
pub struct LlamaCliBackend;

#[allow(deprecated)]
impl InferenceBackend for LlamaCliBackend {
    fn is_ready(&self, config: &TsugiConfig) -> bool {
        crate::inference_router::is_backend_ready(config)
    }

    fn is_ready_for_task(&self, task: EscalationTaskKind, config: &TsugiConfig) -> bool {
        match task {
            EscalationTaskKind::SemanticConflict
            | EscalationTaskKind::MultiFileMerge
            | EscalationTaskKind::FailedVerificationRepair => {
                let probe_state = empty_probe_state();
                matches!(
                    crate::backend_client::select_inference_route(task, &probe_state, config),
                    InferenceRoute::Escalated(_)
                ) || self.is_ready(config)
            }
            EscalationTaskKind::SimpleGitOrDiagnose
            | EscalationTaskKind::AgentPlanning
            | EscalationTaskKind::SplitOrExplain => self.is_ready(config),
        }
    }

    fn generate_plan(
        &self,
        state: &RepoState,
        user_intent: &str,
        config: &TsugiConfig,
    ) -> Result<ResolutionPlan, TsugiError> {
        resolve_with_llm(state, user_intent, config)
    }

    fn generate_plan_with_history(
        &self,
        state: &RepoState,
        user_intent: &str,
        history: &[SessionTurn],
        config: &TsugiConfig,
    ) -> Result<ResolutionPlan, TsugiError> {
        resolve_with_llm_with_history(state, user_intent, history, config)
    }

    fn generate_plan_with_context(
        &self,
        state: &RepoState,
        user_intent: &str,
        observations: &[AgentObservation],
        history: &[SessionTurn],
        config: &TsugiConfig,
    ) -> Result<ResolutionPlan, TsugiError> {
        self.generate_plan_with_context_and_clarification(
            state,
            user_intent,
            observations,
            history,
            None,
            config,
        )
    }

    fn generate_plan_with_context_and_clarification(
        &self,
        state: &RepoState,
        user_intent: &str,
        observations: &[AgentObservation],
        history: &[SessionTurn],
        clarification: Option<&ClarificationContext>,
        config: &TsugiConfig,
    ) -> Result<ResolutionPlan, TsugiError> {
        resolve_with_llm_full_context(
            state,
            user_intent,
            observations,
            history,
            clarification,
            config,
        )
    }

    fn next_agent_step(
        &self,
        state: &RepoState,
        user_intent: &str,
        observations: &[AgentObservation],
        history: &[SessionTurn],
        config: &TsugiConfig,
    ) -> Result<AgentDecision, TsugiError> {
        self.next_agent_step_with_options(
            state,
            user_intent,
            observations,
            history,
            None,
            true,
            config,
        )
    }

    fn next_agent_step_with_options(
        &self,
        state: &RepoState,
        user_intent: &str,
        observations: &[AgentObservation],
        history: &[SessionTurn],
        clarification: Option<&ClarificationContext>,
        allow_clarification: bool,
        config: &TsugiConfig,
    ) -> Result<AgentDecision, TsugiError> {
        self.next_agent_step_for_task(
            state,
            user_intent,
            observations,
            history,
            clarification,
            allow_clarification,
            EscalationTaskKind::AgentPlanning,
            config,
        )
    }

    fn next_agent_step_for_task(
        &self,
        state: &RepoState,
        user_intent: &str,
        observations: &[AgentObservation],
        history: &[SessionTurn],
        clarification: Option<&ClarificationContext>,
        allow_clarification: bool,
        task: EscalationTaskKind,
        config: &TsugiConfig,
    ) -> Result<AgentDecision, TsugiError> {
        crate::inference_router::execute_with_escalation_fallback(
            task,
            state,
            config,
            |endpoint| {
                crate::backend_client::query_agent_step_native(
                    endpoint,
                    state,
                    user_intent,
                    observations,
                    history,
                    clarification,
                    allow_clarification,
                    config,
                )
            },
            || {
                run_local_agent_step(
                    state,
                    user_intent,
                    observations,
                    history,
                    clarification,
                    allow_clarification,
                    config,
                )
            },
        )
    }

    fn explain_streaming(
        &self,
        cmd: &str,
        state: Option<&RepoState>,
        config: &TsugiConfig,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<String, TsugiError> {
        crate::explain::explain_command_streaming(cmd, state, config, on_delta)
    }

    fn split_changes(
        &self,
        files: &[ChangedFile],
        config: &TsugiConfig,
    ) -> Result<SplitCommitPlan, TsugiError> {
        crate::split_inference::split_with_llm(files, config)
    }
}

/// Create a boxed default inference backend.
pub fn default_backend() -> Box<dyn InferenceBackend> {
    Box::new(LlamaCliBackend)
}

/// In-memory fake inference adapter for hermetic unit/integration tests and offline environments.
#[derive(Debug, Clone)]
pub struct MockInferenceBackend {
    canned_plan: Option<ResolutionPlan>,
    canned_split_plan: Option<SplitCommitPlan>,
    agent_sequence: Arc<Mutex<Vec<AgentDecision>>>,
    ready: bool,
}

impl MockInferenceBackend {
    /// Create a mock backend that always returns the specified canned plan.
    pub fn new(canned_plan: ResolutionPlan) -> Self {
        Self {
            canned_plan: Some(canned_plan),
            canned_split_plan: None,
            agent_sequence: Arc::new(Mutex::new(Vec::new())),
            ready: true,
        }
    }

    /// Configure a scripted `SplitCommitPlan` returned by `split_changes()`.
    pub fn with_split_plan(mut self, split_plan: SplitCommitPlan) -> Self {
        self.canned_split_plan = Some(split_plan);
        self
    }

    /// Queue a scripted sequence of `AgentDecision` steps for multi-step agent loop tests.
    pub fn with_agent_sequence(mut self, steps: Vec<AgentDecision>) -> Self {
        let mut reversed = steps;
        reversed.reverse();
        self.agent_sequence = Arc::new(Mutex::new(reversed));
        self
    }

    /// Configure whether the mock backend reports ready.
    pub fn with_ready(mut self, ready: bool) -> Self {
        self.ready = ready;
        self
    }

    /// Create a mock backend with a default safe testing plan.
    pub fn with_default_test_plan() -> Self {
        Self {
            canned_plan: Some(ResolutionPlan {
                root_cause: "Mock resolution".to_string(),
                risk_tier: RiskTier::MutatingSafe,
                execution_steps: vec![ExecutionStep {
                    cmd: "git status".to_string(),
                    explanation: "Check status".to_string(),
                    requires_confirmation: false,
                }],
                rollback_cmd: "git status".to_string(),
                source: PlanSource::LlmPrimary,
                confidence: 1.0,
            }),
            canned_split_plan: None,
            agent_sequence: Arc::new(Mutex::new(Vec::new())),
            ready: true,
        }
    }
}

#[allow(deprecated)]
impl InferenceBackend for MockInferenceBackend {
    fn is_ready(&self, _config: &TsugiConfig) -> bool {
        self.ready
    }

    fn generate_plan(
        &self,
        _state: &RepoState,
        _user_intent: &str,
        _config: &TsugiConfig,
    ) -> Result<ResolutionPlan, TsugiError> {
        self.canned_plan
            .clone()
            .ok_or_else(|| TsugiError::InferenceError("No mock plan configured".to_string()))
    }

    fn next_agent_step(
        &self,
        state: &RepoState,
        user_intent: &str,
        _observations: &[AgentObservation],
        history: &[SessionTurn],
        config: &TsugiConfig,
    ) -> Result<AgentDecision, TsugiError> {
        if let Some(next) = self.agent_sequence.lock().unwrap().pop() {
            return Ok(next);
        }
        let plan = self.generate_plan_with_history(state, user_intent, history, config)?;
        Ok(AgentDecision::Plan(plan))
    }

    fn split_changes(
        &self,
        files: &[ChangedFile],
        _config: &TsugiConfig,
    ) -> Result<SplitCommitPlan, TsugiError> {
        if let Some(plan) = &self.canned_split_plan {
            return Ok(plan.clone());
        }
        if let Some(t0_plan) = crate::tier0_split::try_partition_changes(files) {
            return Ok(t0_plan);
        }
        Ok(SplitCommitPlan {
            summary: "Mock split plan".to_string(),
            commits: vec![ProposedCommit {
                commit_type: "chore".to_string(),
                scope: None,
                message: "chore: commit mock changes".to_string(),
                explanation: "Mock split commit".to_string(),
                files: files.iter().map(|f| f.path.clone()).collect(),
            }],
            unassigned_files: Vec::new(),
        })
    }
}

/// Resolve a Git issue by invoking the local LLM with grammar-constrained generation.
#[allow(deprecated)]
pub fn resolve_with_llm(
    state: &RepoState,
    user_intent: &str,
    config: &TsugiConfig,
) -> Result<ResolutionPlan, TsugiError> {
    resolve_with_llm_with_history(state, user_intent, &[], config)
}

/// System prompt for resolution planning, aligned byte-for-byte with `training/synthetic_generator.py`.
pub const PLAN_SYSTEM_PROMPT: &str = r#"You are tsugi, an expert Git diagnostic and resolution engine. You receive a structured Git repository state and a user's description of their issue. You must output a JSON resolution plan.

Rules:
1. Diagnose the root cause from the repository state.
2. Classify the risk tier: READ_ONLY, MUTATING_SAFE, MUTATING_DANGEROUS, or HISTORY_REWRITE.
3. Output the minimum sequence of Git commands to resolve the issue.
4. Include a rollback command that fully reverses the operation.
5. Never use `git push --force` — always use `git push --force-with-lease`.
6. Never use `git reset --hard` without a prior backup step.
7. Prefer `git switch` over `git checkout` for branch operations.
8. Always preserve uncommitted work — stash before destructive operations."#;

/// GBNF grammar for bounded multi-step agentic decisions.
pub const TSUGI_AGENT_STEP_GBNF: &str = include_str!("../../../grammars/tsugi_agent_step.gbnf");

/// GBNF grammar for post-clarification agentic steps (forbids repeat `ASK_CLARIFICATION`).
pub const TSUGI_AGENT_STEP_POST_CLARIFY_GBNF: &str =
    include_str!("../../../grammars/tsugi_agent_step_post_clarify.gbnf");

/// GBNF grammar for 3-way semantic code conflict resolution.
pub const TSUGI_MERGE_GBNF: &str = include_str!("../../../grammars/tsugi_merge.gbnf");

/// System prompt for multi-step agentic reasoning (`INSPECT` / `RESOLVE_CONFLICT` / `ASK_CLARIFICATION` / `REPLY` / `PLAN`).
pub const AGENT_SYSTEM_PROMPT: &str = r#"You are tsugi, an autonomous enterprise Git agent. You receive [REPO_STATE], optional OBSERVATIONS from previous read-only Git inspections, optional CLARIFICATION_QA, and USER_INTENT.
Choose the next action as strict JSON:
1. "INSPECT": emit `inspect_cmds` (1-3 strictly read-only git commands like `git log --oneline -n 10`, `git rev-list --left-right --count main...develop`, `git merge-base HEAD origin/main`, `git show :1:<file>`, `git reflog -n 10`) when you need more graph/branch/patch context before deciding.
2. "RESOLVE_CONFLICT": emit `conflict_files` when active semantic code conflicts require 3-way merge synthesis rather than blind `--ours`/`--theirs`.
3. "ASK_CLARIFICATION": emit `question` ONLY when user intent is genuinely ambiguous before rewriting shared history or discarding changes (never ask when CLARIFICATION_QA is already present).
4. "REPLY": emit `reply` when answering a read-only question or reporting that no Git changes are needed (for example, a branch is already up to date).
5. "PLAN": emit `plan` (`root_cause`, `risk_tier`, `execution_steps`, `rollback_cmd`, `confidence`) once ready to act.

Safety rules:
- Never claim uncommitted, staged, or untracked changes exist when `STAGED: +0 ~0 -0 R0 | UNSTAGED: ~0 -0 | UNTRACKED: 0`.
- Never use `git push --force` — always use `git push --force-with-lease`.
- Never use `git reset --hard` without a prior backup branch or stash.
- Stash uncommitted changes before destructive operations.
- Put a single git command per execution step (never use `;`, `|`, or newlines in `cmd`), and fulfill only the current USER_INTENT against the current [REPO_STATE]."#;

/// Resolve a Git issue with previous conversation turns included in context.
#[deprecated(note = "Use `resolve_with_llm_full_context` instead")]
#[allow(deprecated)]
pub fn resolve_with_llm_with_history(
    state: &RepoState,
    user_intent: &str,
    session_history: &[SessionTurn],
    config: &TsugiConfig,
) -> Result<ResolutionPlan, TsugiError> {
    resolve_with_llm_with_history_and_observations(state, user_intent, &[], session_history, config)
}

/// Resolve a Git issue with accumulated inspection observations and session history.
#[deprecated(note = "Use `resolve_with_llm_full_context` instead")]
pub fn resolve_with_llm_with_history_and_observations(
    state: &RepoState,
    user_intent: &str,
    observations: &[AgentObservation],
    session_history: &[SessionTurn],
    config: &TsugiConfig,
) -> Result<ResolutionPlan, TsugiError> {
    resolve_with_llm_full_context(
        state,
        user_intent,
        observations,
        session_history,
        None,
        config,
    )
}

/// Resolve a Git issue with observations, session history, and optional resolved clarification.
pub fn resolve_with_llm_full_context(
    state: &RepoState,
    user_intent: &str,
    observations: &[AgentObservation],
    session_history: &[SessionTurn],
    clarification: Option<&ClarificationContext>,
    config: &TsugiConfig,
) -> Result<ResolutionPlan, TsugiError> {
    crate::inference_router::execute_with_escalation_fallback(
        EscalationTaskKind::AgentPlanning,
        state,
        config,
        |endpoint| {
            let route = InferenceRoute::Escalated(endpoint.clone());
            let budgets = resolve_inference_budgets(&route, config);
            let fact_sheet = if budgets.use_expanded_fact_sheet {
                state.to_fact_sheet_expanded(budgets.fact_sheet_char_limit)
            } else {
                state.to_fact_sheet_bounded(budgets.fact_sheet_char_limit)
            };
            let (system_prompt, user_prompt) = crate::formatter::build_prompt_parts_with_limits(
                &fact_sheet,
                user_intent,
                observations,
                session_history,
                clarification,
                config.use_few_shot_examples,
                budgets.history_limit,
                budgets.observation_limit,
            );
            let raw_output = crate::backend_client::query_plain_completion(
                endpoint,
                &system_prompt,
                &user_prompt,
                budgets.plan_generation_tokens,
                config,
            )?;
            debug!("Raw escalated LLM output: {}", raw_output);
            let mut plan = parse_llm_output(&raw_output)?;
            plan.source = PlanSource::LlmPrimary;
            Ok(plan)
        },
        || {
            resolve_with_llm_full_context_local(
                state,
                user_intent,
                observations,
                session_history,
                clarification,
                config,
            )
        },
    )
}

fn resolve_with_llm_full_context_local(
    state: &RepoState,
    user_intent: &str,
    observations: &[AgentObservation],
    session_history: &[SessionTurn],
    clarification: Option<&ClarificationContext>,
    config: &TsugiConfig,
) -> Result<ResolutionPlan, TsugiError> {
    let budgets = resolve_inference_budgets(&InferenceRoute::Local1_5B, config);
    // Step 1: Construct bounded prompt aligned with training schema
    let fact_sheet = if budgets.use_expanded_fact_sheet {
        state.to_fact_sheet_expanded(budgets.fact_sheet_char_limit)
    } else {
        state.to_fact_sheet_bounded(budgets.fact_sheet_char_limit)
    };
    let (system_prompt, user_prompt) = crate::formatter::build_prompt_parts_with_limits(
        &fact_sheet,
        user_intent,
        observations,
        session_history,
        clarification,
        config.use_few_shot_examples,
        budgets.history_limit,
        budgets.observation_limit,
    );
    let chatml_prompt = format_chatml_prompt(&system_prompt, &user_prompt);
    debug!("Constructed prompt ({} chars)", chatml_prompt.len());

    // Step 2: Run inference via local 1.5B server or llama-cli subprocess
    let (raw_output, tier) = query_local_1_5b_with_messages(
        &chatml_prompt,
        Some(("tsugi_plan.gbnf", TSUGI_PLAN_GBNF)),
        budgets.plan_generation_tokens,
        config,
    )?;

    debug!("Raw LLM output: {}", raw_output);

    // Step 3: Parse the structured output
    let mut plan = parse_llm_output(&raw_output)?;
    plan.source = match tier {
        ModelTier::Primary => PlanSource::LlmPrimary,
        ModelTier::Fallback => PlanSource::LlmFallback,
    };

    Ok(plan)
}

/// Perform one agentic step (`INSPECT`, `RESOLVE_CONFLICT`, `ASK_CLARIFICATION`, `REPLY`, or `PLAN`).
#[deprecated(note = "Use `resolve_agent_step_with_options` instead")]
pub fn resolve_agent_step(
    state: &RepoState,
    user_intent: &str,
    observations: &[AgentObservation],
    session_history: &[SessionTurn],
    config: &TsugiConfig,
) -> Result<AgentDecision, TsugiError> {
    resolve_agent_step_with_options(
        state,
        user_intent,
        observations,
        session_history,
        None,
        true,
        config,
    )
}

/// Perform one agentic step with optional clarification context and grammar constraint.
pub fn resolve_agent_step_with_options(
    state: &RepoState,
    user_intent: &str,
    observations: &[AgentObservation],
    session_history: &[SessionTurn],
    clarification: Option<&ClarificationContext>,
    allow_clarification: bool,
    config: &TsugiConfig,
) -> Result<AgentDecision, TsugiError> {
    crate::inference_router::execute_with_escalation_fallback(
        EscalationTaskKind::AgentPlanning,
        state,
        config,
        |endpoint| {
            crate::backend_client::query_agent_step_native(
                endpoint,
                state,
                user_intent,
                observations,
                session_history,
                clarification,
                allow_clarification,
                config,
            )
        },
        || {
            resolve_agent_step_local(
                state,
                user_intent,
                observations,
                session_history,
                clarification,
                allow_clarification,
                config,
            )
        },
    )
}

fn run_local_agent_step(
    state: &RepoState,
    user_intent: &str,
    observations: &[AgentObservation],
    session_history: &[SessionTurn],
    clarification: Option<&ClarificationContext>,
    allow_clarification: bool,
    config: &TsugiConfig,
) -> Result<AgentDecision, TsugiError> {
    if config.agentic_step_mode {
        resolve_agent_step_local(
            state,
            user_intent,
            observations,
            session_history,
            clarification,
            allow_clarification,
            config,
        )
    } else {
        let plan = resolve_with_llm_full_context_local(
            state,
            user_intent,
            observations,
            session_history,
            clarification,
            config,
        )?;
        Ok(AgentDecision::Plan(plan))
    }
}

fn resolve_agent_step_local(
    state: &RepoState,
    user_intent: &str,
    observations: &[AgentObservation],
    session_history: &[SessionTurn],
    clarification: Option<&ClarificationContext>,
    allow_clarification: bool,
    config: &TsugiConfig,
) -> Result<AgentDecision, TsugiError> {
    let budgets = resolve_inference_budgets(&InferenceRoute::Local1_5B, config);
    let fact_sheet = if budgets.use_expanded_fact_sheet {
        state.to_fact_sheet_expanded(budgets.fact_sheet_char_limit)
    } else {
        state.to_fact_sheet_bounded(budgets.fact_sheet_char_limit)
    };
    let (_, user_prompt) = crate::formatter::build_prompt_parts_with_limits(
        &fact_sheet,
        user_intent,
        observations,
        session_history,
        clarification,
        false,
        budgets.history_limit,
        budgets.observation_limit,
    );
    let system_prompt = if config.use_few_shot_examples {
        format!(
            "{AGENT_SYSTEM_PROMPT}\n\nExamples:\n\
[REPO_STATE]\nHEAD: ATTACHED to develop (c4ec293)\nBRANCHES: [\"develop\", \"main\"]\nONGOING_OP: NONE\nCONFLICTS: NONE\nSTAGED: +0 ~0 -0 R0 | UNSTAGED: ~0 -0 | UNTRACKED: 0\nUSER_INTENT: merge develop into main\n\
{{\"action\":\"INSPECT\",\"thought\":\"Check whether develop has commits ahead of main before merging.\",\"inspect_cmds\":[\"git rev-list --left-right --count main...develop\"]}}\n\n\
[REPO_STATE]\nHEAD: ATTACHED to develop (c4ec293)\nBRANCHES: [\"develop\", \"main\"]\nONGOING_OP: NONE\nCONFLICTS: NONE\nSTAGED: +0 ~0 -0 R0 | UNSTAGED: ~0 -0 | UNTRACKED: 0\nOBSERVATIONS:\n$ git rev-list --left-right --count main...develop\n0\t0\nUSER_INTENT: merge develop into main\n\
{{\"action\":\"REPLY\",\"thought\":\"Both branches point to the same commit.\",\"reply\":\"Branch 'main' is already up to date with 'develop' (0 commits ahead/behind).\"}}\n\n\
[REPO_STATE]\nHEAD: ATTACHED to develop (a1b2c3d)\nBRANCHES: [\"develop\", \"main\"]\nONGOING_OP: NONE\nCONFLICTS: NONE\nSTAGED: +0 ~0 -0 R0 | UNSTAGED: ~0 -0 | UNTRACKED: 0\nOBSERVATIONS:\n$ git rev-list --left-right --count main...develop\n0\t3\nUSER_INTENT: merge develop into main\n\
{{\"action\":\"PLAN\",\"thought\":\"develop is 3 commits ahead of main and tree is clean; switch to main and merge develop.\",\"plan\":{{\"root_cause\":\"Local branch 'develop' is 3 commit(s) ahead of 'main'.\",\"risk_tier\":\"MUTATING_SAFE\",\"execution_steps\":[{{\"cmd\":\"git switch main\",\"explanation\":\"Switch to target branch main\",\"requires_confirmation\":false}},{{\"cmd\":\"git merge develop\",\"explanation\":\"Merge develop into main\",\"requires_confirmation\":false}}],\"rollback_cmd\":\"git switch develop\",\"confidence\":0.96}}}}"
        )
    } else {
        AGENT_SYSTEM_PROMPT.to_string()
    };
    let chatml_prompt = format_chatml_prompt(&system_prompt, &user_prompt);
    let grammar_spec = if allow_clarification {
        ("tsugi_agent_step.gbnf", TSUGI_AGENT_STEP_GBNF)
    } else {
        ("tsugi_agent_step_post_clarify.gbnf", TSUGI_AGENT_STEP_POST_CLARIFY_GBNF)
    };

    let (raw_output, tier) = query_local_1_5b_with_messages(
        &chatml_prompt,
        Some(grammar_spec),
        budgets.plan_generation_tokens,
        config,
    )?;

    debug!("Raw agent step output: {}", raw_output);
    let mut decision = parse_agent_step_output(&raw_output)?;
    if let AgentDecision::Plan(ref mut plan) = decision {
        plan.source = match tier {
            ModelTier::Primary => PlanSource::LlmPrimary,
            ModelTier::Fallback => PlanSource::LlmFallback,
        };
    }
    Ok(decision)
}

/// Format a ChatML prompt string from system and user content.
pub fn format_chatml_prompt(system_prompt: &str, user_prompt: &str) -> String {
    format!(
        "<|im_start|>system\n{system_prompt}<|im_end|>\n<|im_start|>user\n{user_prompt}<|im_end|>\n<|im_start|>assistant\n"
    )
}

/// Return `true` when an explicit OpenAI-compatible API endpoint should be preferred
/// over spawning the local managed `llama-server` daemon.
pub fn should_prefer_openai_over_local_daemon(config: &TsugiConfig) -> bool {
    let has_explicit_server = config
        .llama_server_url
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    let has_openai = config
        .openai_api_base
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    !has_explicit_server && has_openai
}

pub(crate) fn empty_probe_state() -> RepoState {
    RepoState {
        repo_root: PathBuf::new(),
        head: crate::types::HeadState::Unborn {
            branch: "main".to_string(),
        },
        ongoing_operation: None,
        conflicts: Vec::new(),
        working_tree: crate::types::WorkingTreeSummary::default(),
        recent_commits: Vec::new(),
        recent_reflog: Vec::new(),
        tracking: None,
        stash_count: 0,
        has_submodules: false,
        safe_rollback_ref: None,
        worktrees: Vec::new(),
        remotes: Vec::new(),
        submodules: Vec::new(),
        is_shallow: false,
        large_files: Vec::new(),
        installed_hooks: Vec::new(),
        graph_metrics: None,
        incoming_commits: Vec::new(),
        branches: Vec::new(),
    }
}

pub(crate) use crate::inference_router::is_local_1_5b_ready;

fn build_openai_plain_endpoint(base_url: &str, config: &TsugiConfig) -> EscalatedEndpoint {
    crate::backend_client::build_openai_endpoint_for_url(base_url, config)
}

/// Execute LLM inference across configured vehicles (explicit llama-server, OpenAI/Anthropic/Gemini
/// HTTP endpoint, auto-managed llama-server daemon, or local llama-cli subprocess) with optional
/// GBNF grammar enforcement.
pub fn query_llm_with_messages(
    system_prompt: &str,
    user_prompt: &str,
    chatml_prompt: &str,
    grammar_spec: Option<(&str, &str)>,
    max_tokens: usize,
    config: &TsugiConfig,
) -> Result<(String, ModelTier), TsugiError> {
    let tier = select_model_tier(config);
    info!("Selected model tier: {:?}", tier);

    let has_explicit_server = config
        .llama_server_url
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    let has_openai = config
        .openai_api_base
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);

    // 1. Explicit external llama-server URL takes highest precedence when configured
    if has_explicit_server {
        match try_query_llama_server(
            config.llama_server_url.as_deref(),
            chatml_prompt,
            grammar_spec.map(|(_, g)| g),
            max_tokens,
        ) {
            ServerQueryOutcome::Response(server_resp) => {
                info!("Received inference from explicit llama-server HTTP endpoint");
                return Ok((server_resp, tier));
            }
            ServerQueryOutcome::Failed(reason) if !has_openai => {
                return Err(TsugiError::InferenceError(reason));
            }
            ServerQueryOutcome::Failed(reason) => {
                warn!("Explicit llama-server failed ({reason}); trying configured API fallback");
            }
            ServerQueryOutcome::Unavailable => {}
        }
    }

    // 2. Explicit API endpoint (`openai_api_base` supporting OpenAiCompatible, Anthropic, Gemini)
    // runs BEFORE auto-spawning the local 1.5B daemon so user-configured larger models win.
    if has_openai
        && let Some(ref base_url) = config.openai_api_base
    {
        let endpoint = build_openai_plain_endpoint(base_url, config);
        match crate::backend_client::query_plain_completion(
            &endpoint,
            system_prompt,
            user_prompt,
            max_tokens,
            config,
        ) {
            Ok(resp) => {
                info!(
                    "Received plain completion from {:?} endpoint",
                    endpoint.protocol
                );
                return Ok((resp, ModelTier::Primary));
            }
            Err(e) => {
                let can_fallback_local =
                    config.escalation_fallback_to_local && is_local_1_5b_ready(config);
                if !can_fallback_local {
                    return Err(e);
                }
                warn!("API endpoint failed ({e}); falling back to local runtime");
            }
        }
    }

    // 3. Auto-managed idle-timeout local llama-server daemon or local llama-cli subprocess
    query_local_1_5b_with_tier(chatml_prompt, grammar_spec, max_tokens, config, tier)
}

pub(crate) fn query_local_1_5b_with_messages(
    chatml_prompt: &str,
    grammar_spec: Option<(&str, &str)>,
    max_tokens: usize,
    config: &TsugiConfig,
) -> Result<(String, ModelTier), TsugiError> {
    query_local_1_5b_with_messages_streaming(
        chatml_prompt,
        grammar_spec,
        max_tokens,
        config,
        &mut |_| {},
    )
}

pub(crate) fn query_local_1_5b_with_messages_streaming(
    chatml_prompt: &str,
    grammar_spec: Option<(&str, &str)>,
    max_tokens: usize,
    config: &TsugiConfig,
    on_delta: &mut dyn FnMut(&str),
) -> Result<(String, ModelTier), TsugiError> {
    let tier = select_model_tier(config);
    info!("Selected model tier (local 1.5B): {:?}", tier);

    if config
        .llama_server_url
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
    {
        match try_query_llama_server_streaming(
            config.llama_server_url.as_deref(),
            chatml_prompt,
            grammar_spec.map(|(_, g)| g),
            max_tokens,
            on_delta,
        ) {
            ServerQueryOutcome::Response(server_resp) => {
                info!("Received inference from explicit llama-server HTTP endpoint");
                return Ok((server_resp, tier));
            }
            ServerQueryOutcome::Failed(reason) => {
                return Err(TsugiError::InferenceError(reason));
            }
            ServerQueryOutcome::Unavailable => {}
        }
    }

    query_local_1_5b_with_tier_streaming(chatml_prompt, grammar_spec, max_tokens, config, tier, on_delta)
}

fn query_local_1_5b_with_tier(
    chatml_prompt: &str,
    grammar_spec: Option<(&str, &str)>,
    max_tokens: usize,
    config: &TsugiConfig,
    tier: ModelTier,
) -> Result<(String, ModelTier), TsugiError> {
    query_local_1_5b_with_tier_streaming(
        chatml_prompt,
        grammar_spec,
        max_tokens,
        config,
        tier,
        &mut |_| {},
    )
}

fn query_local_1_5b_with_tier_streaming(
    chatml_prompt: &str,
    grammar_spec: Option<(&str, &str)>,
    max_tokens: usize,
    config: &TsugiConfig,
    tier: ModelTier,
    on_delta: &mut dyn FnMut(&str),
) -> Result<(String, ModelTier), TsugiError> {
    let has_explicit_server = config
        .llama_server_url
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);

    // Auto-managed idle-timeout local llama-server daemon
    if !has_explicit_server {
        let managed_url = match crate::daemon::ensure_daemon_ready(config) {
            Ok(Some(url)) => Some(url),
            Ok(None) => None,
            Err(e) => {
                warn!("Auto-managed llama-server daemon unavailable ({e}); trying llama-cli");
                None
            }
        };
        match try_query_llama_server_streaming(
            managed_url.as_deref(),
            chatml_prompt,
            grammar_spec.map(|(_, g)| g),
            max_tokens,
            on_delta,
        ) {
            ServerQueryOutcome::Response(server_resp) => {
                info!("Received inference from auto-managed llama-server daemon");
                return Ok((server_resp, tier));
            }
            ServerQueryOutcome::Failed(reason) => {
                return Err(TsugiError::InferenceError(reason));
            }
            ServerQueryOutcome::Unavailable => {}
        }
    }

    // Local llama-cli subprocess
    let model_path = match tier {
        ModelTier::Primary => config.primary_model_path.as_ref(),
        ModelTier::Fallback => config
            .fallback_model_path
            .as_ref()
            .or(config.primary_model_path.as_ref()),
    };

    let model_path = model_path.ok_or_else(|| {
        TsugiError::ConfigError(
            "No model path configured and no local llama-server detected. Run `tsugi setup` to configure a model."
                .into(),
        )
    })?;

    if !model_path.exists() {
        return Err(TsugiError::ModelNotFound {
            path: model_path.clone(),
        });
    }

    let grammar_path = match grammar_spec {
        Some(("tsugi_plan.gbnf", content)) => {
            let path = config
                .grammar_path
                .clone()
                .unwrap_or_else(default_grammar_path);
            ensure_grammar_content(&path, content)?;
            Some(path)
        }
        Some((filename, content)) => {
            let path = crate::config::config_dir().join(filename);
            ensure_grammar_content(&path, content)?;
            Some(path)
        }
        None => None,
    };

    let budgets = resolve_inference_budgets(&InferenceRoute::Local1_5B, config);
    let raw = invoke_llama_cli(
        model_path,
        chatml_prompt,
        grammar_path.as_deref(),
        max_tokens,
        budgets.context_tokens,
        config.n_threads,
        config.prompt_lookup_decoding,
        Some(config),
    )?;

    if !raw.trim().is_empty() {
        on_delta(raw.trim());
    }

    Ok((raw, tier))
}

// ─────────────────────────────────────────────────────────────────────────────
// Model Tier Selection
// ─────────────────────────────────────────────────────────────────────────────

/// Select the model tier based on available system memory.
///
/// - If available RAM >= threshold (default 1.2 GB): use Primary (Qwen2.5-Coder-1.5B)
/// - If available RAM < threshold: use Fallback (Qwen3-0.6B)
pub fn select_model_tier(config: &TsugiConfig) -> ModelTier {
    let mut sys = System::new();
    sys.refresh_memory();

    let available_bytes = sys.available_memory();
    let threshold = config.fallback_memory_threshold_bytes;

    info!(
        "Available memory: {} MB, threshold: {} MB",
        available_bytes / 1_048_576,
        threshold / 1_048_576
    );

    if available_bytes >= threshold {
        ModelTier::Primary
    } else {
        warn!(
            "Low memory detected ({} MB available). Falling back to smaller model.",
            available_bytes / 1_048_576
        );
        ModelTier::Fallback
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Prompt Construction
// ─────────────────────────────────────────────────────────────────────────────

/// Build the inference prompt from the fact sheet and user intent.
pub fn build_prompt(fact_sheet: &str, user_intent: &str) -> String {
    build_prompt_with_history(fact_sheet, user_intent, &[], false)
}

#[allow(dead_code)]
fn build_prompt_parts(
    fact_sheet: &str,
    user_intent: &str,
    observations: &[AgentObservation],
    session_history: &[SessionTurn],
    use_few_shot: bool,
) -> (String, String) {
    build_prompt_parts_with_clarification(
        fact_sheet,
        user_intent,
        observations,
        session_history,
        None,
        use_few_shot,
    )
}

fn build_prompt_parts_with_clarification(
    fact_sheet: &str,
    user_intent: &str,
    observations: &[AgentObservation],
    session_history: &[SessionTurn],
    clarification: Option<&ClarificationContext>,
    use_few_shot: bool,
) -> (String, String) {
    let mut history_str = String::new();
    if !session_history.is_empty() {
        history_str.push_str("\nPREVIOUS_TURNS:\n");
        for turn in session_history.iter().rev().take(3).rev() {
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
    if !observations.is_empty() {
        obs_str.push_str("\nOBSERVATIONS:\n");
        for obs in observations.iter().rev().take(5).rev() {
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

    let user_prompt =
        format!("{fact_sheet}\n{history_str}{obs_str}{clar_str}USER_INTENT: {user_intent}");
    (system_prompt, user_prompt)
}

fn build_prompt_with_history(
    fact_sheet: &str,
    user_intent: &str,
    session_history: &[SessionTurn],
    use_few_shot: bool,
) -> String {
    let (system_prompt, user_prompt) =
        build_prompt_parts(fact_sheet, user_intent, &[], session_history, use_few_shot);
    format_chatml_prompt(&system_prompt, &user_prompt)
}

// ─────────────────────────────────────────────────────────────────────────────
// llama-cli Invocation
// ─────────────────────────────────────────────────────────────────────────────

/// Find a binary in `dir` recursively up to `depth` levels.
pub fn find_binary_recursive(dir: &Path, target_names: &[&str], depth: usize) -> Option<PathBuf> {
    if depth == 0 || !dir.is_dir() {
        return None;
    }
    let entries = std::fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() {
            if let Some(name) = p.file_name().and_then(|n| n.to_str())
                && target_names.iter().any(|t| name.eq_ignore_ascii_case(t)) {
                    return Some(p);
                }
        } else if p.is_dir() {
            subdirs.push(p);
        }
    }
    for sub in subdirs {
        if let Some(found) = find_binary_recursive(&sub, target_names, depth - 1) {
            return Some(found);
        }
    }
    None
}

fn find_llama_binary(
    bin_base: &str,
    explicit: Option<&PathBuf>,
    err_msg: &str,
) -> Result<PathBuf, TsugiError> {
    if let Some(p) = explicit
        && p.exists() {
            return Ok(p.clone());
        }

    if let Ok(output) = Command::new(bin_base).arg("--version").output()
        && output.status.success() {
            return Ok(PathBuf::from(bin_base));
        }

    let exe_name = format!("{bin_base}.exe");
    if let Some(tsugi_bin) = dirs::home_dir().map(|h| h.join(".tsugi").join("bin"))
        && let Some(found) = find_binary_recursive(&tsugi_bin, &[bin_base, &exe_name], 4) {
            return Ok(found);
        }

    let candidates = vec![
        dirs::home_dir().map(|h| h.join(".tsugi").join(&exe_name)),
        dirs::home_dir().map(|h| h.join(".local").join("bin").join(bin_base)),
        dirs::home_dir().map(|h| h.join("llama.cpp").join("build").join("bin").join(bin_base)),
        Some(PathBuf::from(format!("/usr/local/bin/{bin_base}"))),
        dirs::home_dir().map(|h| h.join("llama.cpp").join("build").join("bin").join("Release").join(&exe_name)),
        dirs::data_local_dir().map(|d| d.join("Microsoft").join("WinGet").join("Links").join(&exe_name)),
        dirs::data_local_dir().map(|d| d.join("Programs").join("llama.cpp").join(&exe_name)),
        Some(PathBuf::from(format!("C:\\Program Files\\llama.cpp\\{exe_name}"))),
    ];

    for candidate in candidates.into_iter().flatten() {
        if candidate.exists() {
            return Ok(candidate);
        }
    }

    if let Some(local_app_data) = dirs::data_local_dir() {
        let winget_packages = local_app_data.join("Microsoft").join("WinGet").join("Packages");
        if winget_packages.exists()
            && let Ok(entries) = std::fs::read_dir(&winget_packages) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() && path.file_name().map(|n| n.to_string_lossy().contains("llamacpp")).unwrap_or(false)
                        && let Some(found) = find_binary_recursive(&path, &[bin_base, &exe_name], 3) {
                            return Ok(found);
                        }
                }
            }
    }

    Err(TsugiError::ConfigError(err_msg.to_string()))
}

/// Find the `llama-cli` binary on the system PATH or in common install locations.
pub fn find_llama_cli() -> Result<PathBuf, TsugiError> {
    find_llama_cli_with_config(None)
}

/// Find the `llama-cli` binary, checking an explicit configured path first.
pub fn find_llama_cli_with_config(config: Option<&TsugiConfig>) -> Result<PathBuf, TsugiError> {
    find_llama_binary(
        "llama-cli",
        config.and_then(|c| c.llama_cli_path.as_ref()),
        "llama-cli not found. Install llama.cpp or run `tsugi setup` for guided installation.",
    )
}

/// Find the `llama-server` binary on the system PATH or in common install locations.
pub fn find_llama_server() -> Result<PathBuf, TsugiError> {
    find_llama_server_with_config(None)
}

/// Find the `llama-server` binary, checking an explicit configured path first.
pub fn find_llama_server_with_config(config: Option<&TsugiConfig>) -> Result<PathBuf, TsugiError> {
    find_llama_binary(
        "llama-server",
        config.and_then(|c| c.llama_server_path.as_ref()),
        "llama-server not found. Install llama.cpp or run `tsugi setup` for guided installation.",
    )
}

#[derive(Debug, Clone, Copy, Default)]
struct CliCapabilities {
    single_turn: bool,
    lookup_ngram_min: bool,
}

static CLI_CAPS_CACHE: OnceLock<Mutex<Option<(PathBuf, CliCapabilities)>>> = OnceLock::new();

fn detect_cli_capabilities(cli_bin: &Path) -> CliCapabilities {
    crate::inference_router::cache_binary_probe(&CLI_CAPS_CACHE, cli_bin, || {
        let mut caps = CliCapabilities::default();
        if let Ok(out) = Command::new(cli_bin)
            .arg("--help")
            .stdin(std::process::Stdio::null())
            .output()
        {
            let help_text = format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            caps.single_turn = help_text.contains("--single-turn");
            caps.lookup_ngram_min = help_text.contains("--lookup-ngram-min");
        }
        caps
    })
}

fn strip_cli_prompt_echo(stdout: &str) -> String {
    let after_role = match stdout.rfind("<|im_start|>assistant") {
        Some(idx) => &stdout[idx + "<|im_start|>assistant".len()..],
        None => stdout,
    };
    let cut_idx = ["\n[ Prompt:", "\r\n[ Prompt:", "\nExiting...", "\r\nExiting..."]
        .iter()
        .filter_map(|marker| after_role.find(marker))
        .min()
        .unwrap_or(after_role.len());
    after_role[..cut_idx].trim().to_string()
}

/// Invoke `llama-cli` with optional GBNF grammar constraints and return the raw output.
#[allow(clippy::too_many_arguments)]
fn invoke_llama_cli(
    model_path: &Path,
    prompt: &str,
    grammar_path: Option<&Path>,
    max_tokens: usize,
    ctx_size: usize,
    n_threads: usize,
    prompt_lookup_decoding: bool,
    config: Option<&TsugiConfig>,
) -> Result<String, TsugiError> {
    let llama_cli = find_llama_cli_with_config(config)?;
    let cli_caps = detect_cli_capabilities(&llama_cli);

    let mut cmd = Command::new(&llama_cli);

    cmd.arg("--model")
        .arg(model_path)
        .arg("--prompt")
        .arg(prompt)
        .arg("--n-predict")
        .arg(max_tokens.to_string())
        .arg("--threads")
        .arg(n_threads.to_string())
        .arg("--ctx-size")
        .arg(ctx_size.to_string())
        .arg("--temp")
        .arg("0.1") // Low temperature for deterministic Git commands
        .arg("--repeat-penalty")
        .arg("1.15")
        .arg("--no-display-prompt") // Don't echo the prompt back
        .arg("--log-disable"); // Suppress llama.cpp logs

    if cli_caps.single_turn {
        cmd.arg("--single-turn");
    }

    if let Some(g_path) = grammar_path {
        if !g_path.exists() {
            ensure_grammar_content(g_path, TSUGI_PLAN_GBNF)?;
        }
        cmd.arg("--grammar-file").arg(g_path);
    }

    // Enable prompt lookup decoding for CPU speedup when supported by the installed llama-cli build
    if prompt_lookup_decoding && cli_caps.lookup_ngram_min {
        cmd.arg("--lookup-ngram-min").arg("3");
    }

    // Wait on empty stdin and capture stderr for actionable failure messages
    cmd.stdin(std::process::Stdio::null());

    debug!("Invoking: {:?}", cmd);

    let output = cmd.output().map_err(|e| {
        TsugiError::InferenceError(format!("Failed to execute llama-cli: {e}"))
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(TsugiError::InferenceError(format!(
            "llama-cli exited with status {}: {}",
            output.status, stderr
        )));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(strip_cli_prompt_echo(&stdout))
}

fn streaming_http_client() -> Option<&'static reqwest::blocking::Client> {
    static STREAM_CLIENT: OnceLock<Option<reqwest::blocking::Client>> = OnceLock::new();
    STREAM_CLIENT
        .get_or_init(|| {
            crate::inference_router::build_http_client(
                std::time::Duration::from_millis(500),
                std::time::Duration::from_secs(240),
            )
            .ok()
        })
        .as_ref()
}

pub(crate) enum ServerQueryOutcome {
    Response(String),
    Unavailable,
    Failed(String),
}

/// Attempt to query a configured local llama-server HTTP endpoint using streaming SSE
/// so long CPU generations don't time out mid-stream.
fn try_query_llama_server(
    server_url: Option<&str>,
    prompt: &str,
    grammar: Option<&str>,
    max_tokens: usize,
) -> ServerQueryOutcome {
    try_query_llama_server_streaming(server_url, prompt, grammar, max_tokens, &mut |_| {})
}

/// Attempt to query a configured local llama-server HTTP endpoint via SSE, invoking
/// `on_delta` immediately as each parsed `"content"` chunk arrives (or once on JSON fallback).
fn try_query_llama_server_streaming(
    server_url: Option<&str>,
    prompt: &str,
    grammar: Option<&str>,
    max_tokens: usize,
    on_delta: &mut dyn FnMut(&str),
) -> ServerQueryOutcome {
    let Some(raw_url) = server_url else {
        return ServerQueryOutcome::Unavailable;
    };
    let url_str = raw_url.trim().trim_end_matches('/');
    if url_str.is_empty() {
        return ServerQueryOutcome::Unavailable;
    }
    let endpoint = format!("{url_str}/completion");
    let Some(client) = streaming_http_client() else {
        return ServerQueryOutcome::Unavailable;
    };

    let mut map = serde_json::Map::new();
    map.insert("prompt".to_string(), serde_json::Value::String(prompt.to_string()));
    map.insert("n_predict".to_string(), serde_json::json!(max_tokens));
    map.insert("temperature".to_string(), serde_json::json!(0.1));
    map.insert("repeat_penalty".to_string(), serde_json::json!(1.15));
    map.insert("repeat_last_n".to_string(), serde_json::json!(256));
    map.insert("cache_prompt".to_string(), serde_json::json!(true));
    map.insert("stream".to_string(), serde_json::json!(true));
    map.insert("stop".to_string(), serde_json::json!(["<|im_end|>"]));
    if let Some(g) = grammar {
        map.insert("grammar".to_string(), serde_json::Value::String(g.to_string()));
    }
    let Ok(body) = serde_json::to_string(&map) else {
        return ServerQueryOutcome::Unavailable;
    };

    let resp = match client
        .post(&endpoint)
        .header("Content-Type", "application/json")
        .body(body)
        .send()
    {
        Ok(r) => r,
        Err(e) if e.is_connect() => {
            warn!("llama-server unavailable at {endpoint}: {e}");
            return ServerQueryOutcome::Unavailable;
        }
        Err(e) => {
            return ServerQueryOutcome::Failed(format!(
                "Local llama-server request failed/timed out: {e}"
            ));
        }
    };

    if !resp.status().is_success() {
        let status = resp.status();
        let err_body = resp.text().unwrap_or_default();
        warn!("llama-server /completion returned HTTP {}: {}", status, err_body);
        return ServerQueryOutcome::Failed(format!(
            "Local llama-server returned HTTP {status}: {err_body}"
        ));
    }

    read_llama_server_stream_with_cb(resp, on_delta)
}

#[allow(dead_code)]
fn read_llama_server_stream<R: std::io::Read>(reader: R) -> ServerQueryOutcome {
    read_llama_server_stream_with_cb(reader, &mut |_| {})
}

/// Read a `llama-server` SSE or non-SSE JSON completion stream, forwarding each `"content"`
/// delta chunk immediately to `on_delta` (or once when falling back to plain JSON).
pub(crate) fn read_llama_server_stream_with_cb<R: std::io::Read>(
    reader: R,
    on_delta: &mut dyn FnMut(&str),
) -> ServerQueryOutcome {
    use std::io::BufRead;

    let mut buf_reader = std::io::BufReader::new(reader);
    let mut accumulated = String::new();
    let mut raw_json_fallback = String::new();
    let mut saw_sse = false;
    let mut line = String::new();

    loop {
        line.clear();
        match buf_reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if !saw_sse && trimmed.starts_with('{') {
                    raw_json_fallback.push_str(trimmed);
                    let _ = std::io::Read::read_to_string(&mut buf_reader, &mut raw_json_fallback);
                    let outcome = parse_llama_completion_json(&raw_json_fallback);
                    if let ServerQueryOutcome::Response(ref full) = outcome
                        && !full.is_empty()
                    {
                        on_delta(full);
                    }
                    return outcome;
                }
                if let Some(payload) = trimmed.strip_prefix("data:") {
                    saw_sse = true;
                    let payload = payload.trim();
                    if payload == "[DONE]" {
                        break;
                    }
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(payload) {
                        if let Some(err) = val.get("error").filter(|e| !e.is_null()) {
                            return ServerQueryOutcome::Failed(format!(
                                "llama-server stream error: {err}"
                            ));
                        }
                        if let Some(chunk) = val.get("content").and_then(|c| c.as_str())
                            && !chunk.is_empty()
                        {
                            accumulated.push_str(chunk);
                            on_delta(chunk);
                        }
                        if val.get("stop").and_then(|s| s.as_bool()) == Some(true) {
                            break;
                        }
                    }
                }
            }
            Err(e) => {
                return ServerQueryOutcome::Failed(format!(
                    "Failed reading llama-server stream: {e}"
                ));
            }
        }
    }

    if saw_sse && !accumulated.is_empty() {
        ServerQueryOutcome::Response(accumulated)
    } else if !raw_json_fallback.is_empty() {
        let outcome = parse_llama_completion_json(&raw_json_fallback);
        if let ServerQueryOutcome::Response(ref full) = outcome
            && !full.is_empty()
        {
            on_delta(full);
        }
        outcome
    } else {
        ServerQueryOutcome::Failed("llama-server returned empty completion stream".into())
    }
}

fn parse_llama_completion_json(text: &str) -> ServerQueryOutcome {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(text) else {
        return ServerQueryOutcome::Failed("Failed to parse llama-server JSON response".into());
    };
    match val.get("content").and_then(|c| c.as_str()) {
        Some(content) => ServerQueryOutcome::Response(content.to_string()),
        None => ServerQueryOutcome::Failed("llama-server response missing `content` field".into()),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Output Parsing
// ─────────────────────────────────────────────────────────────────────────────

/// Raw JSON structure expected from the LLM (enforced by GBNF grammar).
#[derive(Debug, Deserialize)]
struct LlmOutput {
    root_cause: String,
    risk_tier: String,
    execution_steps: Vec<LlmStep>,
    rollback_cmd: String,
    #[serde(default)]
    confidence: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct LlmStep {
    cmd: String,
    explanation: String,
    #[serde(default)]
    requires_confirmation: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct AgentStepRaw {
    action: String,
    #[serde(default)]
    thought: String,
    #[serde(default)]
    inspect_cmds: Vec<String>,
    #[serde(default)]
    conflict_files: Vec<String>,
    #[serde(default)]
    question: Option<String>,
    #[serde(default)]
    reply: Option<String>,
    #[serde(default)]
    plan: Option<LlmOutput>,
}

fn llm_output_to_plan(output: LlmOutput) -> ResolutionPlan {
    let risk_tier = match output.risk_tier.to_uppercase().as_str() {
        "READ_ONLY" => RiskTier::ReadOnly,
        "MUTATING_SAFE" => RiskTier::MutatingSafe,
        "MUTATING_DANGEROUS" => RiskTier::MutatingDangerous,
        "HISTORY_REWRITE" => RiskTier::HistoryRewrite,
        _ => RiskTier::MutatingDangerous,
    };

    let execution_steps = output
        .execution_steps
        .into_iter()
        .map(|s| {
            let requires_confirmation = s.requires_confirmation.unwrap_or({
                matches!(risk_tier, RiskTier::MutatingDangerous | RiskTier::HistoryRewrite)
            });
            ExecutionStep {
                cmd: s.cmd,
                explanation: s.explanation,
                requires_confirmation,
            }
        })
        .collect();

    let confidence = output.confidence.unwrap_or(0.85);

    ResolutionPlan {
        root_cause: output.root_cause,
        risk_tier,
        execution_steps,
        rollback_cmd: output.rollback_cmd,
        source: PlanSource::LlmPrimary,
        confidence,
    }
}

/// Parse the raw LLM output (JSON enforced by GBNF) into a `ResolutionPlan`.
fn parse_llm_output(raw: &str) -> Result<ResolutionPlan, TsugiError> {
    let json_str = extract_json(raw)?;
    let output: LlmOutput = serde_json::from_str(&json_str).map_err(|e| {
        TsugiError::InferenceError(format!("Failed to parse LLM JSON output: {e}\nRaw: {raw}"))
    })?;
    Ok(llm_output_to_plan(output))
}

/// Parse an agentic step JSON payload into `AgentDecision` (also accepting flat `ResolutionPlan` JSON).
pub fn parse_agent_step_output(raw: &str) -> Result<AgentDecision, TsugiError> {
    let json_str = extract_json(raw)?;
    if let Ok(step) = serde_json::from_str::<AgentStepRaw>(&json_str) {
        match step.action.to_uppercase().as_str() {
            "INSPECT" => {
                return Ok(AgentDecision::Inspect {
                    thought: step.thought,
                    cmds: step.inspect_cmds,
                });
            }
            "RESOLVE_CONFLICT" => {
                return Ok(AgentDecision::ResolveConflict {
                    thought: step.thought,
                    files: step.conflict_files,
                });
            }
            "ASK_CLARIFICATION" => {
                return Ok(AgentDecision::AskClarification {
                    thought: step.thought,
                    question: step
                        .question
                        .unwrap_or_else(|| "Please clarify how you want to proceed.".to_string()),
                });
            }
            "REPLY" => {
                let reply = step
                    .reply
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| step.thought.clone());
                return Ok(AgentDecision::Reply {
                    thought: step.thought,
                    reply,
                });
            }
            "PLAN" => {
                if let Some(plan) = step.plan {
                    return Ok(AgentDecision::Plan(llm_output_to_plan(plan)));
                }
            }
            _ => {}
        }
    }

    // Graceful fallback if the model emitted a direct ResolutionPlan JSON
    let direct = parse_llm_output(&json_str)?;
    Ok(AgentDecision::Plan(direct))
}

/// Extract the JSON object from potentially noisy LLM output.
///
/// Even with GBNF grammar constraints, the model might occasionally emit
/// a few tokens before or after the JSON. This function finds the first
/// `{` and last `}` to extract the JSON.
fn extract_json(raw: &str) -> Result<String, TsugiError> {
    let start = raw.find('{').ok_or_else(|| {
        TsugiError::InferenceError("LLM output contains no JSON object".to_string())
    })?;

    let end = raw.rfind('}').ok_or_else(|| {
        TsugiError::InferenceError("LLM output contains no closing brace".to_string())
    })?;

    if end < start {
        return Err(TsugiError::InferenceError(
            "Malformed JSON in LLM output".to_string(),
        ));
    }

    Ok(raw[start..=end].to_string())
}

// ─────────────────────────────────────────────────────────────────────────────
// Default Grammar Path
// ─────────────────────────────────────────────────────────────────────────────

/// Returns the default path for the GBNF grammar file.
fn default_grammar_path() -> PathBuf {
    crate::config::config_dir().join("tsugi_plan.gbnf")
}

/// Write or update a GBNF grammar file when missing or out of sync with the embedded schema.
pub fn ensure_grammar_content(path: &Path, content: &str) -> Result<(), TsugiError> {
    if let Ok(existing) = std::fs::read_to_string(path)
        && existing == content {
            return Ok(());
        }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            TsugiError::ConfigError(format!("Failed to create grammar directory: {e}"))
        })?;
    }

    std::fs::write(path, content).map_err(|e| {
        TsugiError::ConfigError(format!("Failed to write grammar file: {e}"))
    })?;

    info!("Created GBNF grammar at: {}", path.display());
    Ok(())
}

/// Generate and write the default GBNF grammar file if it doesn't exist.
pub fn ensure_grammar_file(path: &Path) -> Result<(), TsugiError> {
    ensure_grammar_content(path, TSUGI_PLAN_GBNF)
}

/// The GBNF grammar that constrains LLM output to a valid resolution plan JSON.
pub const TSUGI_PLAN_GBNF: &str = include_str!("../../../grammars/tsugi_plan.gbnf");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::BackendProtocol;

    #[test]
    fn test_extract_json_clean() {
        let input = r#"{"root_cause": "test", "risk_tier": "READ_ONLY", "execution_steps": [{"cmd": "git status", "explanation": "check"}], "rollback_cmd": "none"}"#;
        let result = extract_json(input);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), input);
    }

    #[test]
    fn test_extract_json_with_noise() {
        let input = r#"Here is the plan:
{"root_cause": "test", "risk_tier": "READ_ONLY", "execution_steps": [{"cmd": "git status", "explanation": "check"}], "rollback_cmd": "none"}
Done!"#;
        let result = extract_json(input);
        assert!(result.is_ok());
    }

    #[test]
    fn test_parse_llm_output() {
        let json = r#"{"root_cause": "Detached HEAD at abc1234", "risk_tier": "MUTATING_SAFE", "execution_steps": [{"cmd": "git checkout -b recovery/abc1234", "explanation": "Create recovery branch"}], "rollback_cmd": "git checkout abc1234"}"#;
        let plan = parse_llm_output(json);
        assert!(plan.is_ok());
        let plan = plan.unwrap();
        assert_eq!(plan.risk_tier, RiskTier::MutatingSafe);
        assert_eq!(plan.execution_steps.len(), 1);
        assert_eq!(plan.confidence, 0.85);
    }

    #[test]
    fn test_parse_llm_output_with_confidence_and_confirmation() {
        let json = r#"{"root_cause": "Diverged branch", "risk_tier": "MUTATING_DANGEROUS", "execution_steps": [{"cmd": "git push --force-with-lease origin main", "explanation": "Push with lease", "requires_confirmation": true}], "rollback_cmd": "git reset --hard ORIG_HEAD", "confidence": 0.98}"#;
        let plan = parse_llm_output(json).unwrap();
        assert_eq!(plan.risk_tier, RiskTier::MutatingDangerous);
        assert_eq!(plan.confidence, 0.98);
        assert!(plan.execution_steps[0].requires_confirmation);
    }

    #[test]
    fn test_build_prompt_format() {
        let fact_sheet = "[REPO_STATE]\nHEAD: ATTACHED to main (abc1234)";
        let intent = "fix my rebase";
        let prompt = build_prompt(fact_sheet, intent);

        assert!(prompt.contains("<|im_start|>system"));
        assert!(prompt.contains(fact_sheet));
        assert!(prompt.contains(intent));
        assert!(prompt.contains("USER_INTENT:"));
    }

    #[test]
    fn test_model_tier_selection() {
        let config = TsugiConfig::default();
        let tier = select_model_tier(&config);
        // On any machine with > 1.2 GB free, this should be Primary.
        // We don't assert a specific value since it depends on the test machine.
        assert!(matches!(tier, ModelTier::Primary | ModelTier::Fallback));
    }

    #[test]
    fn test_mock_inference_backend() {
        let backend = MockInferenceBackend::with_default_test_plan();
        let config = TsugiConfig::default();
        let state = RepoState {
            repo_root: std::path::PathBuf::from("/tmp"),
            head: crate::types::HeadState::Unborn {
                branch: "main".to_string(),
            },
            ongoing_operation: None,
            conflicts: vec![],
            working_tree: crate::types::WorkingTreeSummary::default(),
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
            branches: vec![],
        };

        let plan = backend.generate_plan(&state, "test", &config).unwrap();
        assert_eq!(plan.root_cause, "Mock resolution");
        assert_eq!(plan.risk_tier, RiskTier::MutatingSafe);
    }

    #[test]
    fn test_ensure_grammar_content_refreshes_stale_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tsugi_plan.gbnf");
        std::fs::write(&path, "root ::= \"stale\"").unwrap();

        ensure_grammar_content(&path, TSUGI_PLAN_GBNF).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), TSUGI_PLAN_GBNF);
    }

    #[test]
    fn test_strip_cli_prompt_echo_handles_chatml_and_telemetry() {
        let noisy = "<|im_start|>user\n{\"ignored\": 1}<|im_end|>\n<|im_start|>assistant\n{\"ok\": true}\n\n[ Prompt: 2.3 t/s | Generation: 7.1 t/s ]\n\nExiting...\n";
        assert_eq!(strip_cli_prompt_echo(noisy), "{\"ok\": true}");
        assert_eq!(strip_cli_prompt_echo("  {\"raw\": 2}\n"), "{\"raw\": 2}");
    }

    #[test]
    fn test_embedded_gbnf_rules_are_single_line_definitions() {
        for grammar in [
            TSUGI_PLAN_GBNF,
            TSUGI_AGENT_STEP_GBNF,
            TSUGI_AGENT_STEP_POST_CLARIFY_GBNF,
            TSUGI_MERGE_GBNF,
            include_str!("../../../grammars/tsugi_split.gbnf"),
        ] {
            for line in grammar.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                assert!(
                    trimmed.contains("::="),
                    "Non-comment GBNF line lacks `::=` (llama.cpp rejects multi-line rule continuations): {trimmed}"
                );
            }
        }
        assert!(TSUGI_AGENT_STEP_GBNF.contains("REPLY"));
        assert!(TSUGI_AGENT_STEP_POST_CLARIFY_GBNF.contains("REPLY"));
        assert!(!TSUGI_AGENT_STEP_POST_CLARIFY_GBNF.contains("ASK_CLARIFICATION"));
    }

    #[test]
    fn test_build_prompt_parts_never_injects_semicolon_in_history() {
        let state = RepoState {
            repo_root: std::path::PathBuf::from("/tmp"),
            head: crate::types::HeadState::Attached {
                branch: "main".to_string(),
                commit_sha: "f0f8592".to_string(),
            },
            ongoing_operation: None,
            conflicts: vec![],
            working_tree: crate::types::WorkingTreeSummary::default(),
            recent_commits: vec![],
            recent_reflog: vec![],
            tracking: Some(crate::types::TrackingInfo {
                upstream: "origin/main".to_string(),
                ahead: 1,
                behind: 0,
            }),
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
            branches: vec![],
        };
        let history = vec![SessionTurn {
            user_prompt: "merge develop into main".to_string(),
            assistant_response: "Merged develop".to_string(),
            executed: true,
            commands_executed: vec![
                "git checkout main".to_string(),
                "git merge develop".to_string(),
            ],
            outcome_note: None,
        }];

        let (_, user_prompt) =
            build_prompt_parts(&state.to_fact_sheet(), "push this branch", &[], &history, false);
        assert!(user_prompt.contains("[completed: git checkout main && git merge develop]"));
        assert!(!user_prompt.contains(" ; "));
    }

    #[test]
    fn test_read_llama_server_stream_handles_sse_and_plain_json() {
        let sse = "data: {\"content\":\"{\\\"ok\\\":\",\"stop\":false}\n\ndata: {\"content\":\"true}\",\"stop\":true}\n\n";
        let mut sse_chunks = Vec::new();
        match read_llama_server_stream_with_cb(sse.as_bytes(), &mut |d| {
            sse_chunks.push(d.to_string())
        }) {
            ServerQueryOutcome::Response(s) => assert_eq!(s, "{\"ok\":true}"),
            _ => panic!("expected SSE response"),
        }
        assert_eq!(sse_chunks, vec!["{\"ok\":".to_string(), "true}".to_string()]);

        let plain = "{\"content\":\"{\\\"ok\\\":false}\"}";
        let mut plain_chunks = Vec::new();
        match read_llama_server_stream_with_cb(plain.as_bytes(), &mut |d| {
            plain_chunks.push(d.to_string())
        }) {
            ServerQueryOutcome::Response(s) => assert_eq!(s, "{\"ok\":false}"),
            _ => panic!("expected plain JSON response"),
        }
        assert_eq!(plain_chunks, vec!["{\"ok\":false}".to_string()]);
    }

    #[test]
    fn test_llama_cli_backend_explain_streaming_via_mock_llama_server_sse() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || loop {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            if request_line.trim().is_empty() {
                continue;
            }
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line == "\n" || line.is_empty() {
                    break;
                }
                if let Some(rest) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_length = rest.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; content_length];
            reader.read_exact(&mut body).unwrap();
            let val: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(val["stream"].as_bool(), Some(true));

            let sse_body = concat!(
                "data: {\"content\":\"Streams \",\"stop\":false}\n\n",
                "data: {\"content\":\"local \",\"stop\":false}\n\n",
                "data: {\"content\":\"tokens.\",\"stop\":true}\n\n"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse_body.len(),
                sse_body
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.flush().unwrap();
            break;
        });

        let cfg = TsugiConfig {
            llama_server_url: Some(format!("http://{addr}")),
            ..Default::default()
        };
        let backend = LlamaCliBackend;
        let mut chunks = Vec::new();
        let full = backend
            .explain_streaming("git custom-stream --check", None, &cfg, &mut |d| {
                chunks.push(d.to_string())
            })
            .expect("explain_streaming via llama-server should succeed");
        handle.join().unwrap();

        assert_eq!(
            chunks,
            vec![
                "Streams ".to_string(),
                "local ".to_string(),
                "tokens.".to_string()
            ]
        );
        assert_eq!(full, "Streams local tokens.");
    }

    #[test]
    fn test_parse_agent_step_reply_and_clarification_prompt() {
        let raw = r#"{"action":"REPLY","thought":"Branches match","reply":"Branch 'main' is already up to date with 'develop'."}"#;
        match parse_agent_step_output(raw).unwrap() {
            AgentDecision::Reply { thought, reply } => {
                assert_eq!(thought, "Branches match");
                assert!(reply.contains("already up to date"));
            }
            other => panic!("Expected Reply, got {other:?}"),
        }

        let clar = ClarificationContext {
            question: "Should I stash first?".to_string(),
            answer: "Working tree is clean".to_string(),
        };
        let (_, user_prompt) = build_prompt_parts_with_clarification(
            "[REPO_STATE]\nHEAD: ATTACHED to develop (c4ec293)",
            "merge develop into main",
            &[],
            &[],
            Some(&clar),
            false,
        );
        assert!(user_prompt.contains("CLARIFICATION_QA:"));
        assert!(user_prompt.contains("ASSISTANT_QUESTION: Should I stash first?"));
        assert!(user_prompt.contains("USER_ANSWER: Working tree is clean"));
    }

    #[test]
    fn test_should_prefer_openai_over_local_daemon() {
        let mut cfg = TsugiConfig::default();
        assert!(!should_prefer_openai_over_local_daemon(&cfg));

        cfg.openai_api_base = Some("http://127.0.0.1:11434/v1".to_string());
        assert!(should_prefer_openai_over_local_daemon(&cfg));

        cfg.llama_server_url = Some("http://127.0.0.1:8089".to_string());
        assert!(!should_prefer_openai_over_local_daemon(&cfg));
    }

    struct CapturedHttpReq {
        path: String,
        headers_lower: String,
        body: serde_json::Value,
    }

    fn spawn_mock_http_server_with_bodies(
        responses: Vec<(u16, String)>,
    ) -> (String, std::thread::JoinHandle<Vec<CapturedHttpReq>>) {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock listener");
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}");

        let handle = std::thread::spawn(move || {
            let mut captured = Vec::new();
            let mut iter = responses.into_iter();
            let mut next_item = iter.next();
            while let Some((status, resp_body)) = next_item.take() {
                let (mut stream, _) = listener.accept().expect("accept connection");
                let mut reader = BufReader::new(stream.try_clone().unwrap());

                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                if request_line.trim().is_empty() {
                    // Ignore bare TCP readiness probes without consuming a mocked response.
                    next_item = Some((status, resp_body));
                    continue;
                }
                let path = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();

                let mut headers_lower = String::new();
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line == "\n" || line.is_empty() {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if let Some(rest) = lower.strip_prefix("content-length:") {
                        content_length = rest.trim().parse::<usize>().unwrap_or(0);
                    }
                    headers_lower.push_str(&lower);
                }

                let mut body_bytes = vec![0u8; content_length];
                if content_length > 0 {
                    reader.read_exact(&mut body_bytes).unwrap();
                }
                let body = serde_json::from_slice(&body_bytes).unwrap_or(serde_json::Value::Null);
                captured.push(CapturedHttpReq {
                    path,
                    headers_lower,
                    body,
                });

                let status_text = if status == 200 { "OK" } else { "ERROR" };
                let http_resp = format!(
                    "HTTP/1.1 {status} {status_text}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                stream.write_all(http_resp.as_bytes()).unwrap();
                stream.flush().unwrap();
                next_item = iter.next();
            }
            captured
        });

        (url, handle)
    }

    #[test]
    fn test_is_ready_for_task_respects_merge_only_and_gates() {
        let backend = LlamaCliBackend;
        let mut cfg = TsugiConfig {
            merge_api_base: Some("https://api.openai.com/v1".to_string()),
            merge_model: Some("gpt-4o".to_string()),
            ..Default::default()
        };

        // Escalation tasks report ready whenever merge_api_base is configured
        assert!(backend.is_ready_for_task(EscalationTaskKind::SemanticConflict, &cfg));
        assert!(backend.is_ready_for_task(EscalationTaskKind::MultiFileMerge, &cfg));
        assert!(backend.is_ready_for_task(EscalationTaskKind::FailedVerificationRepair, &cfg));

        // Non-escalation tasks defer strictly to is_ready(config)
        let base_ready = backend.is_ready(&cfg);
        assert_eq!(
            backend.is_ready_for_task(EscalationTaskKind::SimpleGitOrDiagnose, &cfg),
            base_ready
        );
        assert_eq!(
            backend.is_ready_for_task(EscalationTaskKind::AgentPlanning, &cfg),
            base_ready
        );
        assert_eq!(
            backend.is_ready_for_task(EscalationTaskKind::SplitOrExplain, &cfg),
            base_ready
        );

        // Disabling gates falls back to is_ready(config)
        cfg.escalate_semantic_conflicts = false;
        cfg.escalate_multi_file_merges = false;
        cfg.escalate_failed_repairs = false;
        assert_eq!(
            backend.is_ready_for_task(EscalationTaskKind::SemanticConflict, &cfg),
            base_ready
        );
        assert_eq!(
            backend.is_ready_for_task(EscalationTaskKind::MultiFileMerge, &cfg),
            base_ready
        );
        assert_eq!(
            backend.is_ready_for_task(EscalationTaskKind::FailedVerificationRepair, &cfg),
            base_ready
        );
    }

    #[test]
    fn test_local_1_5b_llama_server_retains_chatml_and_gbnf() {
        let completion_json = serde_json::json!({
            "content": r#"{"action":"REPLY","thought":"clean","reply":"All good."}"#
        })
        .to_string();
        let (url, handle) = spawn_mock_http_server_with_bodies(vec![(200, completion_json)]);

        let cfg = TsugiConfig {
            llama_server_url: Some(url),
            agentic_step_mode: true,
            ..Default::default()
        };

        let state = empty_probe_state();
        let backend = LlamaCliBackend;
        let decision = backend
            .next_agent_step_for_task(
                &state,
                "check status",
                &[],
                &[],
                None,
                true,
                EscalationTaskKind::AgentPlanning,
                &cfg,
            )
            .expect("local 1.5B llama-server should succeed");

        assert!(matches!(decision, AgentDecision::Reply { .. }));

        let reqs = handle.join().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].path, "/completion");
        let prompt = reqs[0].body["prompt"].as_str().unwrap();
        assert!(prompt.contains("<|im_start|>system"));
        assert!(prompt.contains("<|im_end|>"));
        assert_eq!(reqs[0].body["grammar"].as_str().unwrap(), TSUGI_AGENT_STEP_GBNF);
        assert_eq!(reqs[0].body["n_predict"].as_u64().unwrap(), 384);
    }

    #[test]
    fn test_escalated_next_agent_step_uses_native_tools_without_chatml_or_gbnf() {
        let tool_resp = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {
                            "name": "resolve_conflict",
                            "arguments": r#"{"thought":"Semantic conflict needs synthesis","files":["src/lib.rs"]}"#
                        }
                    }]
                }
            }]
        })
        .to_string();
        let (url, handle) = spawn_mock_http_server_with_bodies(vec![(200, tool_resp)]);

        // Even with agentic_step_mode == false, escalated route uses native tool calling
        let cfg = TsugiConfig {
            merge_api_base: Some(format!("{url}/v1")),
            merge_model: Some("gpt-4o".to_string()),
            agentic_step_mode: false,
            ..Default::default()
        };

        let mut state = empty_probe_state();
        state.conflicts.push(crate::types::ConflictEntry {
            path: "src/lib.rs".to_string(),
            conflict_type: crate::types::ConflictType::BothModified,
            primary_hunk: None,
            hunks: vec![],
        });

        let backend = LlamaCliBackend;
        let decision = backend
            .next_agent_step_for_task(
                &state,
                "resolve conflict",
                &[],
                &[],
                None,
                true,
                EscalationTaskKind::SemanticConflict,
                &cfg,
            )
            .expect("escalated native tool call should succeed");

        match decision {
            AgentDecision::ResolveConflict { files, .. } => {
                assert_eq!(files, vec!["src/lib.rs".to_string()]);
            }
            other => panic!("Expected ResolveConflict, got {other:?}"),
        }

        let reqs = handle.join().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].path, "/v1/chat/completions");
        assert!(reqs[0].body["tools"].is_array());
        assert_eq!(reqs[0].body["max_tokens"].as_u64().unwrap(), 4096);
        let serialized = reqs[0].body.to_string();
        assert!(!serialized.contains("<|im_start|>"));
        assert!(!serialized.contains("grammar"));
    }

    #[test]
    fn test_escalated_fallback_and_repair_fail_closed() {
        // Obtain a closed localhost port for unreachable merge_api_base
        let closed_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_addr = closed_listener.local_addr().unwrap();
        drop(closed_listener);

        let local_resp = serde_json::json!({
            "content": r#"{"action":"REPLY","thought":"fallback","reply":"Local 1.5B fallback worked."}"#
        })
        .to_string();
        let (local_url, handle) = spawn_mock_http_server_with_bodies(vec![(200, local_resp)]);

        let cfg = TsugiConfig {
            merge_api_base: Some(format!("http://{closed_addr}/v1")),
            llama_server_url: Some(local_url),
            escalation_fallback_to_local: true,
            ..Default::default()
        };

        let mut state = empty_probe_state();
        state.conflicts.push(crate::types::ConflictEntry {
            path: "src/lib.rs".to_string(),
            conflict_type: crate::types::ConflictType::BothModified,
            primary_hunk: None,
            hunks: vec![],
        });

        let backend = LlamaCliBackend;

        // 1. FailedVerificationRepair MUST fail closed (never fall back to 1.5B)
        let repair_res = backend.next_agent_step_for_task(
            &state,
            "repair build",
            &[],
            &[],
            None,
            false,
            EscalationTaskKind::FailedVerificationRepair,
            &cfg,
        );
        assert!(
            repair_res.is_err(),
            "FailedVerificationRepair must not fall back to local 1.5B"
        );

        // 2. SemanticConflict falls back to local 1.5B when escalation_fallback_to_local == true
        let conflict_res = backend
            .next_agent_step_for_task(
                &state,
                "resolve conflict",
                &[],
                &[],
                None,
                true,
                EscalationTaskKind::SemanticConflict,
                &cfg,
            )
            .expect("SemanticConflict should fall back to local 1.5B");
        match conflict_res {
            AgentDecision::Reply { reply, .. } => {
                assert_eq!(reply, "Local 1.5B fallback worked.");
            }
            other => panic!("Expected Reply from fallback, got {other:?}"),
        }

        let reqs = handle.join().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].path, "/completion");
    }

    #[test]
    fn test_query_llm_with_messages_supports_anthropic_protocol() {
        let anthropic_resp = serde_json::json!({
            "content": [{ "type": "text", "text": "Anthropic completion ok" }]
        })
        .to_string();
        let (url, handle) = spawn_mock_http_server_with_bodies(vec![(200, anthropic_resp)]);

        let cfg = TsugiConfig {
            openai_api_base: Some(url),
            openai_protocol: Some(BackendProtocol::Anthropic),
            openai_model: Some("claude-sonnet-4-20250514".to_string()),
            merge_api_key: Some("sk-ant-plain".to_string()),
            ..Default::default()
        };

        let (text, tier) =
            query_llm_with_messages("sys prompt", "usr prompt", "<|im_start|>ignored", None, 512, &cfg)
                .expect("query_llm_with_messages should dispatch Anthropic");
        assert_eq!(text, "Anthropic completion ok");
        assert_eq!(tier, ModelTier::Primary);

        let reqs = handle.join().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].path, "/v1/messages");
        assert!(reqs[0].headers_lower.contains("anthropic-version: 2023-06-01"));
        assert!(reqs[0].headers_lower.contains("x-api-key: sk-ant-plain"));
    }

    #[test]
    fn test_resolve_with_llm_full_context_respects_escalated_context_tokens() {
        let plan_json = serde_json::json!({
            "choices": [{
                "message": {
                    "content": r#"{"root_cause":"Big conflict","risk_tier":"MUTATING_SAFE","execution_steps":[{"cmd":"git status","explanation":"Check","requires_confirmation":false}],"rollback_cmd":"git status","confidence":0.9}"#
                }
            }]
        })
        .to_string();

        let (url, handle) = spawn_mock_http_server_with_bodies(vec![
            (200, plan_json.clone()),
            (200, plan_json),
        ]);

        // Build a large RepoState (> 50k chars of conflict hunks) so the budget cap is exercised
        let mut state = empty_probe_state();
        for i in 0..8 {
            let raw_lines: Vec<String> = (0..60)
                .map(|l| format!("conflict_{i}_line_{l}_{}", "Z".repeat(100)))
                .collect();
            state.conflicts.push(crate::types::ConflictEntry {
                path: format!("src/mod_{i}.rs"),
                conflict_type: crate::types::ConflictType::BothModified,
                primary_hunk: Some(crate::types::ConflictHunk {
                    file_path: format!("src/mod_{i}.rs"),
                    ours_branch: "HEAD".to_string(),
                    theirs_branch: "feature".to_string(),
                    ours_content: vec![],
                    theirs_content: vec![],
                    raw_lines,
                    total_lines: 60,
                }),
                hunks: vec![],
            });
        }

        let cfg_small = TsugiConfig {
            merge_api_base: Some(format!("{url}/v1")),
            escalated_context_tokens: 8192,
            ..Default::default()
        };
        resolve_with_llm_full_context(&state, "resolve conflicts", &[], &[], None, &cfg_small)
            .expect("8192 budget plan should succeed");

        let cfg_large = TsugiConfig {
            merge_api_base: Some(format!("{url}/v1")),
            escalated_context_tokens: 32768,
            ..Default::default()
        };
        resolve_with_llm_full_context(&state, "resolve conflicts", &[], &[], None, &cfg_large)
            .expect("32768 budget plan should succeed");

        let reqs = handle.join().unwrap();
        assert_eq!(reqs.len(), 2);
        let msg_small = reqs[0].body["messages"][1]["content"].as_str().unwrap();
        let msg_large = reqs[1].body["messages"][1]["content"].as_str().unwrap();

        assert!(
            msg_small.chars().count() <= 8192 + 256,
            "Expected 8192-bounded prompt, got {} chars",
            msg_small.chars().count()
        );
        assert!(
            msg_large.chars().count() > 20_000 && msg_large.chars().count() <= 32768 + 256,
            "Expected ~32768-bounded prompt, got {} chars",
            msg_large.chars().count()
        );
    }

    #[test]
    fn test_local_stronger_context_scales_budgets_while_default_1_5b_is_preserved() {
        let plan_resp = serde_json::json!({
            "content": r#"{"root_cause":"Big conflict","risk_tier":"MUTATING_SAFE","execution_steps":[{"cmd":"git status","explanation":"Check","requires_confirmation":false}],"rollback_cmd":"git status","confidence":0.9}"#
        })
        .to_string();
        let step_resp = serde_json::json!({
            "content": r#"{"action":"REPLY","thought":"ok","reply":"Checked."}"#
        })
        .to_string();

        let (url, handle) = spawn_mock_http_server_with_bodies(vec![
            (200, plan_resp.clone()),
            (200, step_resp.clone()),
            (200, plan_resp),
            (200, step_resp),
        ]);

        let mut state = empty_probe_state();
        for i in 0..8 {
            let raw_lines: Vec<String> = (0..40)
                .map(|l| format!("conflict_{i}_line_{l}_{}", "Q".repeat(90)))
                .collect();
            state.conflicts.push(crate::types::ConflictEntry {
                path: format!("src/file_{i}.rs"),
                conflict_type: crate::types::ConflictType::BothModified,
                primary_hunk: Some(crate::types::ConflictHunk {
                    file_path: format!("src/file_{i}.rs"),
                    ours_branch: "HEAD".to_string(),
                    theirs_branch: "feat".to_string(),
                    ours_content: vec![],
                    theirs_content: vec![],
                    raw_lines,
                    total_lines: 40,
                }),
                hunks: vec![],
            });
        }
        let history: Vec<SessionTurn> = (0..8)
            .map(|i| SessionTurn {
                user_prompt: format!("hist_prompt_{i}"),
                assistant_response: format!("hist_resp_{i}"),
                executed: true,
                commands_executed: vec![],
                outcome_note: None,
            })
            .collect();
        let observations: Vec<AgentObservation> = (0..12)
            .map(|i| AgentObservation {
                cmd: format!("git log -{i}"),
                output: format!("obs_out_{i}"),
            })
            .collect();

        // 1. Default 1.5B (2048 ctx, 512 gen, 4 steps): compact 4500/3/5/384 unchanged
        let cfg_default = TsugiConfig {
            llama_server_url: Some(url.clone()),
            ..Default::default()
        };
        resolve_with_llm_full_context_local(
            &state,
            "resolve conflicts",
            &observations,
            &history,
            None,
            &cfg_default,
        )
        .expect("default local plan should succeed");
        resolve_agent_step_local(
            &state,
            "resolve conflicts",
            &observations,
            &history,
            None,
            true,
            &cfg_default,
        )
        .expect("default local step should succeed");

        // 2. Stronger local (16384 ctx, 1024 gen): scaled fact sheet, 6 history, 10 obs, 1024 tokens
        let cfg_strong = TsugiConfig {
            llama_server_url: Some(url),
            max_context_tokens: 16384,
            max_generation_tokens: 1024,
            ..Default::default()
        };
        resolve_with_llm_full_context_local(
            &state,
            "resolve conflicts",
            &observations,
            &history,
            None,
            &cfg_strong,
        )
        .expect("stronger local plan should succeed");
        resolve_agent_step_local(
            &state,
            "resolve conflicts",
            &observations,
            &history,
            None,
            true,
            &cfg_strong,
        )
        .expect("stronger local step should succeed");

        let reqs = handle.join().unwrap();
        assert_eq!(reqs.len(), 4);

        for idx in [0, 1] {
            let p = reqs[idx].body["prompt"].as_str().unwrap();
            assert_eq!(reqs[idx].body["n_predict"].as_u64().unwrap(), 384);
            assert!(p.contains("hist_prompt_7"));
            assert!(!p.contains("hist_prompt_4"));
            assert!(p.contains("obs_out_11"));
            assert!(!p.contains("obs_out_6"));
            assert!(p.chars().count() < 8000);
        }

        for idx in [2, 3] {
            let p = reqs[idx].body["prompt"].as_str().unwrap();
            assert_eq!(reqs[idx].body["n_predict"].as_u64().unwrap(), 1024);
            assert!(p.contains("hist_prompt_2"));
            assert!(!p.contains("hist_prompt_1\n"));
            assert!(p.contains("obs_out_2"));
            assert!(!p.contains("obs_out_1\n"));
            assert!(
                p.chars().count() > 15_000,
                "Stronger local (16384) must expand fact sheet beyond 4500 chars, got {}",
                p.chars().count()
            );
        }
    }
}
