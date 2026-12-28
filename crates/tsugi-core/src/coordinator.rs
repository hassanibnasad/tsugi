//! # Tsugi Engine: Unified Core Coordinator
//!
//! The primary deep module of `tsugi-core`. Provides a single cohesive interface
//! for repository inspection, diagnostic planning, safety verification, shadow
//! snapshotting, and supervised execution.
//!
//! ## Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────┐
//! │                         TsugiEngine                         │
//! ├─────────────┬─────────────┬──────────────┬──────────────────┤
//! │ probe.rs    │ tier0.rs    │ engine.rs    │ safety_vault.rs  │
//! │ libgit2     │ Fast-path   │ Inference    │ Git refs +       │
//! │ inspection  │ rules       │ backend      │ SQLite ledger    │
//! └─────────────┴─────────────┴──────────────┴──────────────────┘
//!                                │
//!                     ExecutionObserver Seam
//!                                │
//!                 Terminal / Headless / Test Adapters
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use tracing::info;

use crate::backend_client::{
    ESCALATED_EDIT_SYSTEM_PROMPT, RepairToolAction, ToolTurnMessage, parse_repair_tool_call,
    query_merge_or_repair_tools, select_escalation_endpoint,
};
use crate::engine::{InferenceBackend, default_backend};
use crate::executor::{
    ExecutionObserver, execute_git_command, execute_plan_with_observer,
    execute_plan_with_observer_partial,
};
use crate::guardrail;
use crate::ledger::OperationRecord;
use crate::merge_resolver::{
    EDIT_REPAIR_MAX_TOOL_TURNS, detect_targeted_verifications, execute_repair_tool_action,
    format_verification_targets_summary, run_verification_targets,
};
use crate::probe;
use crate::safety_vault::SafetyVault;
use crate::tier0;
use crate::tier0_split;
use crate::types::{
    AgentDecision, AgentObservation, ClarificationContext, EscalatedEndpoint, EscalationTaskKind,
    ExecutionStep, HeadState, InferenceRoute, PlanSource, RepoState, ResolutionPlan, RiskTier,
    SessionTurn, SnapshotRecord, SplitCommitPlan, TsugiConfig, TsugiError,
    resolve_inference_budgets,
};

/// Outcome of the diagnostic planning phase.
#[derive(Debug, Clone)]
pub enum PlanOutcome {
    /// A resolution plan is ready to execute.
    Ready(ResolutionPlan),
    /// Local model setup is required before complex issues can be resolved.
    SetupNeeded,
}

enum CheckpointExecOutcome {
    Succeeded {
        executed: Vec<String>,
        snapshot: Option<SnapshotRecord>,
    },
    Failed {
        partial: Vec<String>,
        snapshot: Option<SnapshotRecord>,
        error: TsugiError,
    },
}

/// Outcome of a bounded multi-step agentic planning cycle (`Observe -> Inspect -> Act`).
#[derive(Debug, Clone)]
pub enum AgentPlanOutcome {
    /// A guardrail-verified resolution plan is ready to execute.
    Ready {
        plan: ResolutionPlan,
        observations: Vec<AgentObservation>,
    },
    /// Conflicted files require 3-way semantic merge synthesis before Git execution continues.
    ResolveConflicts {
        thought: String,
        files: Vec<String>,
        observations: Vec<AgentObservation>,
    },
    /// Ambiguous intent requires clarification from the developer before mutation.
    ClarificationNeeded {
        thought: String,
        question: String,
        observations: Vec<AgentObservation>,
    },
    /// Direct informational reply or no-op report (e.g. branch already up to date).
    Reply {
        thought: String,
        reply: String,
        observations: Vec<AgentObservation>,
    },
    /// Local model setup is required.
    SetupNeeded,
}

/// Outcome of executing a plan with automatic re-probe and recovery support.
#[derive(Debug, Clone)]
pub enum RecoveryExecutionOutcome {
    /// All initial steps succeeded cleanly.
    Completed {
        executed_commands: Vec<String>,
        snapshot: Option<SnapshotRecord>,
    },
    /// An error occurred mid-plan, but an agentic recovery plan succeeded.
    Recovered {
        initial_commands: Vec<String>,
        recovery_plan: ResolutionPlan,
        recovery_commands: Vec<String>,
        snapshot: Option<SnapshotRecord>,
    },
    /// Execution failed and was left protected by a SafetyVault snapshot for `tsugi undo`.
    FailedWithSnapshot {
        executed_commands: Vec<String>,
        failed_cmd: String,
        error: String,
        snapshot: Option<SnapshotRecord>,
    },
}

/// Outcome of a full end-to-end resolution.
#[derive(Debug, Clone)]
pub enum ResolutionOutcome {
    /// Plan was successfully executed.
    Executed {
        plan: ResolutionPlan,
        executed_commands: Vec<String>,
        snapshot: Option<SnapshotRecord>,
    },
    /// Execution was aborted by user or policy.
    Aborted {
        plan: ResolutionPlan,
        reason: String,
    },
    /// Model setup is required to generate a plan.
    SetupNeeded,
}

/// Summary of a single file touched during a permissioned escalated edit session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditFileSummary {
    pub path: String,
    pub created: bool,
    pub diff_preview: Vec<String>,
}

/// Summary presented for user confirmation after bounded edits and targeted verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditSessionSummary {
    pub user_intent: String,
    pub endpoint_model: String,
    pub files: Vec<EditFileSummary>,
    pub verification_command: Option<String>,
    pub verification_passed: bool,
    pub verification_output_tail: Option<String>,
    pub repair_iterations_used: usize,
    pub assistant_note: Option<String>,
}

/// Outcome of a permissioned non-Git escalated edit/test session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditSessionOutcome {
    /// Model produced zero file modifications; unused `SafetyVault` checkpoint was discarded.
    NoChanges { note: String },
    /// Edits were verified and approved (recorded in `SafetyVault` for `tsugi undo`).
    Applied { summary: EditSessionSummary },
    /// User declined the edits; `SafetyVault` restored the pre-edit repository state cleanly.
    RolledBack { summary: EditSessionSummary },
}

/// Perform a read-only diagnosis (probe + Tier-0 + guardrail verification)
/// without opening the SQLite `SafetyVault` ledger.
pub fn diagnose_readonly(
    repo_path: &Path,
    config: &TsugiConfig,
) -> Result<(RepoState, Option<ResolutionPlan>), TsugiError> {
    let state = probe::probe_repo_state(repo_path)?;
    let plan = match tier0::try_resolve(&state, "") {
        Some(raw) => Some(guardrail::apply_guardrails(raw, config)?),
        None => None,
    };
    Ok((state, plan))
}

/// The core Tsugi engine deep module.
pub struct TsugiEngine {
    config: TsugiConfig,
    vault: SafetyVault,
    inference: Box<dyn InferenceBackend>,
}

impl TsugiEngine {
    /// Construct a new TsugiEngine using default config, SafetyVault, and CLI inference backend.
    pub fn new(config: TsugiConfig) -> Result<Self, TsugiError> {
        let vault = SafetyVault::open_default()?;
        let inference = default_backend();
        Ok(Self {
            config,
            vault,
            inference,
        })
    }

    /// Construct a TsugiEngine with injected components (ideal for testing or alternative adapters).
    pub fn with_components(
        config: TsugiConfig,
        vault: SafetyVault,
        inference: Box<dyn InferenceBackend>,
    ) -> Self {
        Self {
            config,
            vault,
            inference,
        }
    }

    /// Layer 1: Probe repository state.
    pub fn probe(&self, repo_path: &Path) -> Result<RepoState, TsugiError> {
        probe::probe_repo_state(repo_path)
    }

    /// Layer 2 & 3: Produce a guardrail-verified plan for the current repository state and intent.
    pub fn plan(&self, state: &RepoState, user_intent: &str) -> Result<PlanOutcome, TsugiError> {
        self.plan_with_history(state, user_intent, &[])
    }

    /// Layer 2 & 3: Produce a guardrail-verified plan using current state, intent, and conversational history.
    pub fn plan_with_history(
        &self,
        state: &RepoState,
        user_intent: &str,
        session_history: &[SessionTurn],
    ) -> Result<PlanOutcome, TsugiError> {
        let has_intent = !user_intent.trim().is_empty() || !session_history.is_empty();
        let task_kind = task_kind_for_state(state);
        let is_ready = self.inference.is_ready_for_task(task_kind, &self.config);

        // Path A: Bare zero-intent diagnostic (`tsugi fix` with empty intent) -> Tier-0 fast-path
        if user_intent.trim().is_empty() && session_history.is_empty() && state.conflicts.is_empty()
            && let Some(t0_plan) = tier0::try_resolve(state, user_intent) {
                info!("Tier-0 fast-path resolved bare repository state");
                let guarded = guardrail::apply_guardrails(t0_plan, &self.config)?;
                return Ok(PlanOutcome::Ready(guarded));
            }

        // Path B: Pure LLM-first for natural-language / conversational intents when LLM is ready
        if has_intent && is_ready {
            info!("Invoking local LLM inference backend (LLM-first primary brain)");
            #[allow(deprecated)]
            match self.inference.generate_plan_with_history(
                state,
                user_intent,
                session_history,
                &self.config,
            ) {
                Ok(raw_plan) => {
                    let guarded = guardrail::apply_guardrails(raw_plan, &self.config)?;
                    return Ok(PlanOutcome::Ready(guarded));
                }
                Err(e) => {
                    tracing::warn!(
                        "Local LLM inference encountered error ({e}); attempting Tier-0 offline fallback"
                    );
                    if let Some(t0_plan) = tier0::try_resolve(state, user_intent) {
                        let guarded = guardrail::apply_guardrails(t0_plan, &self.config)?;
                        return Ok(PlanOutcome::Ready(guarded));
                    }
                    return Err(e);
                }
            }
        }

        // Path C: Offline fallback when LLM is not yet configured
        if has_intent && !is_ready {
            info!("Local LLM not ready — using Tier-0 deterministic offline fallback");
            if let Some(t0_plan) = tier0::try_resolve(state, user_intent) {
                let guarded = guardrail::apply_guardrails(t0_plan, &self.config)?;
                return Ok(PlanOutcome::Ready(guarded));
            }
            return Ok(PlanOutcome::SetupNeeded);
        }

        // Zero-intent without a Tier-0 match: consult LLM if ready or signal SetupNeeded
        if is_ready {
            #[allow(deprecated)]
            match self.inference.generate_plan_with_history(
                state,
                user_intent,
                session_history,
                &self.config,
            ) {
                Ok(raw_plan) => {
                    let guarded = guardrail::apply_guardrails(raw_plan, &self.config)?;
                    return Ok(PlanOutcome::Ready(guarded));
                }
                Err(_) => return Ok(PlanOutcome::SetupNeeded),
            }
        }

        Ok(PlanOutcome::SetupNeeded)
    }

    /// Bounded multi-step agent loop (`Observe -> Inspect -> Act`): runs strictly read-only
    /// inspection commands when requested by the backend before emitting a final plan,
    /// replying directly, delegating conflict resolution, or requesting clarification.
    pub fn plan_agentic(
        &self,
        repo_path: &Path,
        user_intent: &str,
        session_history: &[SessionTurn],
    ) -> Result<AgentPlanOutcome, TsugiError> {
        self.plan_agentic_inner(repo_path, user_intent, session_history, None, true)
    }

    /// Resume bounded multi-step agentic planning after the user answered a clarification
    /// question. Suppresses repeat `ASK_CLARIFICATION` decisions and guarantees a plan or reply.
    pub fn plan_agentic_after_clarification(
        &self,
        repo_path: &Path,
        user_intent: &str,
        clarification: &ClarificationContext,
        session_history: &[SessionTurn],
    ) -> Result<AgentPlanOutcome, TsugiError> {
        self.plan_agentic_inner(
            repo_path,
            user_intent,
            session_history,
            Some(clarification),
            false,
        )
    }

    fn plan_agentic_inner(
        &self,
        repo_path: &Path,
        user_intent: &str,
        session_history: &[SessionTurn],
        clarification: Option<&ClarificationContext>,
        allow_clarification: bool,
    ) -> Result<AgentPlanOutcome, TsugiError> {
        let mut state = self.probe(repo_path)?;
        let has_intent = !user_intent.trim().is_empty() || !session_history.is_empty();
        let task_kind = task_kind_for_state(&state);
        let is_ready = self.inference.is_ready_for_task(task_kind, &self.config);

        // Bare zero-intent (`tsugi fix` / `diagnose`) still resolves deterministically via Tier-0
        if clarification.is_none()
            && user_intent.trim().is_empty()
            && session_history.is_empty()
            && state.conflicts.is_empty()
            && let Some(t0_plan) = tier0::try_resolve(&state, user_intent)
        {
            let guarded = guardrail::apply_guardrails(t0_plan, &self.config)?;
            return Ok(AgentPlanOutcome::Ready {
                plan: guarded,
                observations: Vec::new(),
            });
        }

        if !has_intent || !is_ready {
            return match self.plan_with_history(&state, user_intent, session_history)? {
                PlanOutcome::Ready(plan) => Ok(AgentPlanOutcome::Ready {
                    plan,
                    observations: Vec::new(),
                }),
                PlanOutcome::SetupNeeded => Ok(AgentPlanOutcome::SetupNeeded),
            };
        }

        let budgets = self.inference.budgets_for_task(task_kind, &state, &self.config);
        let max_steps = budgets.max_agent_steps;
        let inspect_char_limit = budgets.inspect_char_limit;
        let mut observations: Vec<AgentObservation> = Vec::new();
        let mut guardrail_retried = false;

        for step_idx in 0..max_steps {
            let decision = match self.inference.next_agent_step_for_task(
                &state,
                user_intent,
                &observations,
                session_history,
                clarification,
                allow_clarification,
                task_kind,
                &self.config,
            ) {
                Ok(d) => d,
                Err(e) => {
                    if let Some(t0_plan) = tier0::try_resolve(&state, user_intent) {
                        let guarded = guardrail::apply_guardrails(t0_plan, &self.config)?;
                        return Ok(AgentPlanOutcome::Ready {
                            plan: guarded,
                            observations,
                        });
                    }
                    return Err(e);
                }
            };

            match decision {
                AgentDecision::Inspect { .. } | AgentDecision::ReadOnlyTools { .. } => {
                    info!("Agent step {}: running read-only inspection/tools", step_idx + 1);
                    if !self.dispatch_read_only_agent_decision(
                        repo_path,
                        decision,
                        inspect_char_limit,
                        &mut observations,
                        &mut state,
                        true,
                    )? {
                        break;
                    }
                }
                AgentDecision::ResolveConflict { thought, files } => {
                    return Ok(AgentPlanOutcome::ResolveConflicts {
                        thought,
                        files,
                        observations,
                    });
                }
                AgentDecision::AskClarification { thought, question } => {
                    if allow_clarification {
                        return Ok(AgentPlanOutcome::ClarificationNeeded {
                            thought,
                            question,
                            observations,
                        });
                    }
                    // Post-clarification fallback: force concrete plan resolution via tsugi_plan.gbnf
                    break;
                }
                AgentDecision::Reply { thought, reply } => {
                    return Ok(AgentPlanOutcome::Reply {
                        thought,
                        reply,
                        observations,
                    });
                }
                AgentDecision::Plan(raw_plan) => {
                    match guardrail::apply_guardrails(raw_plan, &self.config) {
                        Ok(guarded) => {
                            return Ok(AgentPlanOutcome::Ready {
                                plan: guarded,
                                observations,
                            });
                        }
                        Err(e) => {
                            let is_syntax_err = is_shell_syntax_policy_error(&e);
                            if is_syntax_err && !guardrail_retried && step_idx + 1 < max_steps {
                                guardrail_retried = true;
                                observations.push(AgentObservation {
                                    cmd: "guardrail_check".to_string(),
                                    output: format!(
                                        "Previous plan rejected ({e}). Re-plan strictly for USER_INTENT='{user_intent}' with one valid git command per step and no ';' operator."
                                    ),
                                });
                                continue;
                            }
                            if is_syntax_err
                                && let Some(t0_plan) = tier0::try_resolve(&state, user_intent) {
                                    let guarded =
                                        guardrail::apply_guardrails(t0_plan, &self.config)?;
                                    return Ok(AgentPlanOutcome::Ready {
                                        plan: guarded,
                                        observations,
                                    });
                                }
                            return Err(e);
                        }
                    }
                }
            }
        }

        // Final fallback if max inspection iterations elapsed or post-clarification needs strict plan
        #[allow(deprecated)]
        let final_plan = self
            .inference
            .generate_plan_with_context_and_clarification(
                &state,
                user_intent,
                &observations,
                session_history,
                clarification,
                &self.config,
            )?;
        match guardrail::apply_guardrails(final_plan, &self.config) {
            Ok(guarded) => Ok(AgentPlanOutcome::Ready {
                plan: guarded,
                observations,
            }),
            Err(e) => {
                if is_shell_syntax_policy_error(&e)
                    && let Some(t0_plan) = tier0::try_resolve(&state, user_intent) {
                        let guarded = guardrail::apply_guardrails(t0_plan, &self.config)?;
                        return Ok(AgentPlanOutcome::Ready {
                            plan: guarded,
                            observations,
                        });
                    }
                Err(e)
            }
        }
    }

    /// Single shared dispatcher for `Inspect` and `ReadOnlyTools` agent decisions.
    /// Returns `Ok(false)` when the decision carried no actions and the loop should stop.
    fn dispatch_read_only_agent_decision(
        &self,
        repo_path: &Path,
        decision: AgentDecision,
        inspect_char_limit: usize,
        observations: &mut Vec<AgentObservation>,
        state: &mut RepoState,
        fail_on_reprobe: bool,
    ) -> Result<bool, TsugiError> {
        match decision {
            AgentDecision::Inspect { cmds, .. } => {
                if cmds.is_empty() {
                    return Ok(false);
                }
                for cmd in cmds.into_iter().take(3) {
                    let obs_out = if guardrail::is_read_only_inspection(&cmd) {
                        match execute_git_command(&cmd, repo_path) {
                            Ok(out) => {
                                let trimmed = out.trim();
                                if trimmed.is_empty() {
                                    "(command succeeded with empty output)".to_string()
                                } else {
                                    trimmed.chars().take(inspect_char_limit).collect()
                                }
                            }
                            Err(e) => format!("(inspect command failed: {e})"),
                        }
                    } else {
                        "(blocked by read-only inspection guardrail: only non-mutating git queries allowed during INSPECT)".to_string()
                    };
                    observations.push(AgentObservation {
                        cmd,
                        output: obs_out,
                    });
                }
            }
            AgentDecision::ReadOnlyTools { calls, .. } => {
                if calls.is_empty() {
                    return Ok(false);
                }
                for call in calls.into_iter().take(5) {
                    let cmd = call.display_label();
                    let (output, _is_error) = crate::read_tools::execute_read_only_tool(
                        repo_path,
                        &call,
                        inspect_char_limit,
                    );
                    observations.push(AgentObservation { cmd, output });
                }
            }
            _ => return Ok(false),
        }

        match self.probe(repo_path) {
            Ok(reprobed) => *state = reprobed,
            Err(e) if fail_on_reprobe => return Err(e),
            Err(_) => {}
        }
        Ok(true)
    }

    /// Single shared checkpoint -> execute (partial-aware) -> audit-record helper.
    fn checkpoint_execute_and_record(
        &self,
        repo_path: &Path,
        plan: &ResolutionPlan,
        user_intent: &str,
        observer: &dyn ExecutionObserver,
    ) -> CheckpointExecOutcome {
        let snapshot = if self.config.auto_snapshot && plan.risk_tier != RiskTier::ReadOnly {
            match self.vault.checkpoint(repo_path, plan) {
                Ok(s) => Some(s),
                Err(e) => {
                    return CheckpointExecOutcome::Failed {
                        partial: Vec::new(),
                        snapshot: None,
                        error: e,
                    };
                }
            }
        } else {
            None
        };

        match execute_plan_with_observer_partial(plan, repo_path, observer) {
            Ok(executed) => {
                if let Err(e) = self.vault.record_execution(
                    &repo_path.to_string_lossy(),
                    user_intent,
                    plan,
                    &executed,
                    true,
                    snapshot.as_ref().map(|s| s.id.as_str()),
                ) {
                    return CheckpointExecOutcome::Failed {
                        partial: executed,
                        snapshot,
                        error: e,
                    };
                }
                CheckpointExecOutcome::Succeeded { executed, snapshot }
            }
            Err((partial, error)) => CheckpointExecOutcome::Failed {
                partial,
                snapshot,
                error,
            },
        }
    }

    /// Execute a plan under `SafetyVault` protection and, on non-abort Git error, re-probe
    /// state and attempt a bounded multi-step recovery loop (supporting `Inspect` -> `Plan`).
    pub fn execute_with_recovery(
        &self,
        repo_path: &Path,
        plan: &ResolutionPlan,
        user_intent: &str,
        observer: &dyn ExecutionObserver,
    ) -> Result<RecoveryExecutionOutcome, TsugiError> {
        let plan = guardrail::apply_guardrails(plan.clone(), &self.config)?;
        match self.checkpoint_execute_and_record(repo_path, &plan, user_intent, observer) {
            CheckpointExecOutcome::Succeeded { executed, snapshot } => {
                Ok(RecoveryExecutionOutcome::Completed {
                    executed_commands: executed,
                    snapshot,
                })
            }
            CheckpointExecOutcome::Failed {
                partial: initial_commands,
                snapshot,
                error:
                    TsugiError::ExecutionFailed {
                        cmd: failed_cmd,
                        reason,
                    },
            } if reason == "Aborted by user" => {
                self.vault.record_execution(
                    &repo_path.to_string_lossy(),
                    user_intent,
                    &plan,
                    &initial_commands,
                    false,
                    snapshot.as_ref().map(|s| s.id.as_str()),
                )?;
                Err(TsugiError::ExecutionFailed {
                    cmd: failed_cmd,
                    reason,
                })
            }
            CheckpointExecOutcome::Failed {
                partial: initial_commands,
                snapshot,
                error:
                    TsugiError::ExecutionFailed {
                        cmd: failed_cmd,
                        reason,
                    },
            } => {
                if self.inference.is_ready_for_task(
                    EscalationTaskKind::FailedVerificationRepair,
                    &self.config,
                ) && !reason.contains("Timed out")
                    && let Ok(mut new_state) = self.probe(repo_path)
                {
                    observer.on_step_output("Step failed — checking AI recovery options...");
                    let budgets = self.inference.budgets_for_task(
                        EscalationTaskKind::FailedVerificationRepair,
                        &new_state,
                        &self.config,
                    );
                    let max_recovery_attempts = budgets.max_recovery_steps;
                    let inspect_char_limit = budgets.inspect_char_limit;
                    let bounded_reason: String =
                        reason.chars().take(inspect_char_limit).collect();
                    let mut err_obs = vec![AgentObservation {
                        cmd: failed_cmd.clone(),
                        output: format!(
                            "FAILED: {bounded_reason} (prior executed steps: {})",
                            if initial_commands.is_empty() {
                                "none".to_string()
                            } else {
                                initial_commands.join(" && ")
                            }
                        ),
                    }];
                    let recovery_intent = format!(
                        "Recover from failed step `{failed_cmd}` while addressing: {user_intent}"
                    );

                    for _ in 0..max_recovery_attempts {
                        let Ok(decision) = self.inference.next_agent_step_for_task(
                            &new_state,
                            &recovery_intent,
                            &err_obs,
                            &[],
                            None,
                            false,
                            EscalationTaskKind::FailedVerificationRepair,
                            &self.config,
                        ) else {
                            break;
                        };

                        match decision {
                            AgentDecision::Inspect { .. } | AgentDecision::ReadOnlyTools { .. } => {
                                if !self
                                    .dispatch_read_only_agent_decision(
                                        repo_path,
                                        decision,
                                        inspect_char_limit,
                                        &mut err_obs,
                                        &mut new_state,
                                        false,
                                    )
                                    .unwrap_or(false)
                                {
                                    break;
                                }
                            }
                            AgentDecision::Plan(raw_recovery) => {
                                if let Ok(guarded_recovery) =
                                    guardrail::apply_guardrails(raw_recovery, &self.config)
                                    && let Ok(rec_cmds) = execute_plan_with_observer(
                                        &guarded_recovery,
                                        repo_path,
                                        observer,
                                    )
                                {
                                    let mut all_cmds = initial_commands.clone();
                                    all_cmds.extend(rec_cmds.clone());
                                    self.vault.record_execution(
                                        &repo_path.to_string_lossy(),
                                        user_intent,
                                        &guarded_recovery,
                                        &all_cmds,
                                        true,
                                        snapshot.as_ref().map(|s| s.id.as_str()),
                                    )?;
                                    return Ok(RecoveryExecutionOutcome::Recovered {
                                        initial_commands,
                                        recovery_plan: guarded_recovery,
                                        recovery_commands: rec_cmds,
                                        snapshot,
                                    });
                                }
                                break;
                            }
                            AgentDecision::ResolveConflict { .. }
                            | AgentDecision::AskClarification { .. }
                            | AgentDecision::Reply { .. } => break,
                        }
                    }
                }

                self.vault.record_execution(
                    &repo_path.to_string_lossy(),
                    user_intent,
                    &plan,
                    &initial_commands,
                    false,
                    snapshot.as_ref().map(|s| s.id.as_str()),
                )?;
                Ok(RecoveryExecutionOutcome::FailedWithSnapshot {
                    executed_commands: initial_commands,
                    failed_cmd,
                    error: reason,
                    snapshot,
                })
            }
            CheckpointExecOutcome::Failed { error, .. } => Err(error),
        }
    }

    /// Layer 4: Execute a resolution plan with shadow snapshotting and audit logging.
    #[deprecated(note = "Prefer `execute_with_recovery`")]
    pub fn execute(
        &self,
        repo_path: &Path,
        plan: &ResolutionPlan,
        user_intent: &str,
        observer: &dyn ExecutionObserver,
    ) -> Result<Vec<String>, TsugiError> {
        let plan = guardrail::apply_guardrails(plan.clone(), &self.config)?;
        match self.checkpoint_execute_and_record(repo_path, &plan, user_intent, observer) {
            CheckpointExecOutcome::Succeeded { executed, .. } => Ok(executed),
            CheckpointExecOutcome::Failed {
                partial,
                snapshot,
                error,
            } => {
                self.vault.record_execution(
                    &repo_path.to_string_lossy(),
                    user_intent,
                    &plan,
                    &partial,
                    false,
                    snapshot.as_ref().map(|s| s.id.as_str()),
                )?;
                Err(error)
            }
        }
    }

    /// End-to-end resolution convenience method: probes state, plans fix, and executes.
    #[deprecated(note = "Prefer `plan_agentic` + `execute_with_recovery`")]
    pub fn resolve(
        &self,
        repo_path: &Path,
        user_intent: &str,
        observer: &dyn ExecutionObserver,
    ) -> Result<ResolutionOutcome, TsugiError> {
        let state = self.probe(repo_path)?;

        match self.plan(&state, user_intent)? {
            PlanOutcome::Ready(plan) => {
                match self.checkpoint_execute_and_record(repo_path, &plan, user_intent, observer) {
                    CheckpointExecOutcome::Succeeded {
                        executed: executed_commands,
                        snapshot,
                    } => Ok(ResolutionOutcome::Executed {
                        plan,
                        executed_commands,
                        snapshot,
                    }),
                    CheckpointExecOutcome::Failed {
                        partial,
                        snapshot,
                        error: TsugiError::ExecutionFailed { reason, .. },
                    } if reason == "Aborted by user" => {
                        self.vault.record_execution(
                            &repo_path.to_string_lossy(),
                            user_intent,
                            &plan,
                            &partial,
                            false,
                            snapshot.as_ref().map(|s| s.id.as_str()),
                        )?;
                        Ok(ResolutionOutcome::Aborted { plan, reason })
                    }
                    CheckpointExecOutcome::Failed {
                        partial,
                        snapshot,
                        error,
                    } => {
                        self.vault.record_execution(
                            &repo_path.to_string_lossy(),
                            user_intent,
                            &plan,
                            &partial,
                            false,
                            snapshot.as_ref().map(|s| s.id.as_str()),
                        )?;
                        Err(error)
                    }
                }
            }
            PlanOutcome::SetupNeeded => Ok(ResolutionOutcome::SetupNeeded),
        }
    }

    /// Roll back the most recent tsugi operation.
    pub fn undo(&self, repo_path: &Path) -> Result<Option<SnapshotRecord>, TsugiError> {
        self.vault.rollback_latest(repo_path)
    }

    /// Retrieve recent operation audit history.
    pub fn history(
        &self,
        repo_path: Option<&str>,
        limit: usize,
    ) -> Result<Vec<OperationRecord>, TsugiError> {
        self.vault.recent_operations(repo_path, limit)
    }

    /// Clean up old snapshot refs older than `days`.
    pub fn cleanup(&self, repo_path: &Path, days: u32) -> Result<usize, TsugiError> {
        self.vault.cleanup(repo_path, days)
    }

    /// Layer 1 + 3/2: Enumerate changed files and construct an atomic split commit plan.
    /// Prefers intelligent LLM semantic clustering whenever an inference backend is ready,
    /// falling back to deterministic Tier-0 heuristics only when offline or on inference failure.
    pub fn plan_split(&self, repo_path: &Path) -> Result<SplitCommitPlan, TsugiError> {
        let changed = probe::probe_changed_files(repo_path)?;
        if changed.is_empty() {
            return Err(TsugiError::ExecutionFailed {
                cmd: "tsugi split".to_string(),
                reason: "Working tree is completely clean. No changes to split.".to_string(),
            });
        }

        let mut llm_err: Option<TsugiError> = None;
        if self.inference.is_ready(&self.config) {
            info!("Invoking local LLM inference backend for semantic commit splitting");
            match self.inference.split_changes(&changed, &self.config) {
                Ok(mut plan) => {
                    crate::split_inference::reconcile_unassigned_non_scratch(&mut plan, &changed);
                    if !plan.commits.is_empty() {
                        info!(
                            "LLM split produced {} commit(s), {} unassigned file(s)",
                            plan.commits.len(),
                            plan.unassigned_files.len()
                        );
                        return Ok(plan);
                    }
                    tracing::warn!(
                        "LLM split produced 0 commits after normalization; falling back to Tier-0 partitioning"
                    );
                }
                Err(e) => {
                    tracing::warn!(
                        "LLM split inference failed ({e}); attempting Tier-0 offline fallback"
                    );
                    llm_err = Some(e);
                }
            }
        } else {
            info!("Local LLM not ready — attempting Tier-0 offline commit partitioning");
        }

        if let Some(t0_plan) = tier0_split::try_partition_changes(&changed) {
            info!(
                "Tier-0 offline fallback partitioned {} commits",
                t0_plan.commits.len()
            );
            return Ok(t0_plan);
        }

        if let Some(err) = llm_err {
            return Err(err);
        }

        Err(TsugiError::ConfigError(
            "Local LLM is not configured and changes could not be partitioned offline. Run `tsugi setup` first."
                .into(),
        ))
    }

    /// Layer 4: Progressively execute the commits in a SplitCommitPlan under safety snapshot protection.
    pub fn execute_split(
        &self,
        repo_path: &Path,
        plan: &SplitCommitPlan,
        observer: &dyn ExecutionObserver,
    ) -> Result<Vec<String>, TsugiError> {
        if plan.commits.is_empty() {
            return Err(TsugiError::ExecutionFailed {
                cmd: "tsugi split".to_string(),
                reason: "Split plan contains no commits".to_string(),
            });
        }

        let synthetic_steps: Vec<ExecutionStep> = plan
            .commits
            .iter()
            .map(|commit| ExecutionStep {
                cmd: format!("git commit -m \"{}\"", commit.message),
                explanation: commit.explanation.clone(),
                requires_confirmation: false,
            })
            .collect();

        // 1. Create a shadow safety checkpoint before any changes
        let synth_plan = ResolutionPlan {
            root_cause: format!("Pre-split snapshot: {}", plan.summary),
            risk_tier: RiskTier::MutatingSafe,
            execution_steps: synthetic_steps,
            rollback_cmd: "git reset --soft HEAD~".to_string(),
            source: PlanSource::Tier0,
            confidence: 1.0,
        };
        let snapshot = self.vault.checkpoint(repo_path, &synth_plan)?;
        info!(
            "Safety checkpoint {} created before split commits",
            snapshot.id
        );
        observer.on_plan_start(&synth_plan);

        // Clear any pre-staged index entries (protected by the snapshot above) so cluster 1
        // does not accidentally sweep unrelated previously-staged files.
        let has_head = crate::executor::run_git_args(repo_path, &["rev-parse", "--verify", "HEAD"], 30)
            .map(|o| o.success)
            .unwrap_or(false);
        let reset_args: &[&str] = if has_head {
            &["reset", "-q"]
        } else {
            &["rm", "-r", "--cached", "-q", "."]
        };
        if let Ok(out) = crate::executor::run_git_args(repo_path, reset_args, 30)
            && !out.success
        {
            tracing::warn!("Pre-split index reset warning: {}", out.stderr.trim());
        }

        let mut executed_commits = Vec::new();
        let total = plan.commits.len();

        // 2. Execute each commit in sequence
        for (idx, commit) in plan.commits.iter().enumerate() {
            let step = &synth_plan.execution_steps[idx];
            observer.on_step_start(idx + 1, total, step);
            info!(
                "Staging and committing cluster {}/{}: {}",
                idx + 1,
                total,
                commit.message
            );

            // Stage only the files for this commit
            let mut add_args: Vec<&str> = Vec::with_capacity(2 + commit.files.len());
            add_args.push("add");
            add_args.push("--");
            for file in &commit.files {
                add_args.push(file.as_str());
            }

            let add_out = crate::executor::run_git_args(repo_path, &add_args, 60).map_err(|e| {
                observer.on_step_complete(idx + 1, step, false);
                let _ = self.vault.record_execution(
                    &repo_path.to_string_lossy(),
                    "tsugi split",
                    &synth_plan,
                    &executed_commits,
                    false,
                    Some(&snapshot.id),
                );
                TsugiError::ExecutionFailed {
                    cmd: format!("git add for commit {}", commit.message),
                    reason: e.to_string(),
                }
            })?;

            if !add_out.success {
                let err = add_out.stderr;
                observer.on_step_complete(idx + 1, step, false);
                let _ = self.vault.rollback_snapshot(repo_path, &snapshot);
                let _ = self.vault.record_execution(
                    &repo_path.to_string_lossy(),
                    "tsugi split",
                    &synth_plan,
                    &executed_commits,
                    false,
                    Some(&snapshot.id),
                );
                return Err(TsugiError::ExecutionFailed {
                    cmd: format!("git add for {}", commit.message),
                    reason: format!("Failed staging files: {err}"),
                });
            }

            // Execute git commit -m
            let commit_out = crate::executor::run_git_args(
                repo_path,
                &["commit", "-m", &commit.message],
                60,
            )
            .map_err(|e| {
                observer.on_step_complete(idx + 1, step, false);
                let _ = self.vault.record_execution(
                    &repo_path.to_string_lossy(),
                    "tsugi split",
                    &synth_plan,
                    &executed_commits,
                    false,
                    Some(&snapshot.id),
                );
                TsugiError::ExecutionFailed {
                    cmd: format!("git commit -m \"{}\"", commit.message),
                    reason: e.to_string(),
                }
            })?;

            if !commit_out.success {
                let err = commit_out.stderr;
                observer.on_step_complete(idx + 1, step, false);
                let _ = self.vault.rollback_snapshot(repo_path, &snapshot);
                let _ = self.vault.record_execution(
                    &repo_path.to_string_lossy(),
                    "tsugi split",
                    &synth_plan,
                    &executed_commits,
                    false,
                    Some(&snapshot.id),
                );
                return Err(TsugiError::ExecutionFailed {
                    cmd: format!("git commit -m \"{}\"", commit.message),
                    reason: format!("Failed committing changes: {err}"),
                });
            }

            observer.on_step_complete(idx + 1, step, true);
            executed_commits.push(commit.message.clone());
        }

        // Record execution in audit ledger
        self.vault.record_execution(
            &repo_path.to_string_lossy(),
            "tsugi split",
            &synth_plan,
            &executed_commits,
            true,
            Some(&snapshot.id),
        )?;
        observer.on_plan_complete(&synth_plan, executed_commits.len());

        Ok(executed_commits)
    }

    /// Probe repository state and return any guardrail-verified Tier-0 plan.
    /// Layer 1 + Layer 2 + Layer 4 guardrail check: read-only diagnosis returning
    /// repo state and any guardrail-verified Tier-0 plan without touching `SafetyVault`.
    pub fn diagnose(
        &self,
        repo_path: &Path,
    ) -> Result<(RepoState, Option<ResolutionPlan>), TsugiError> {
        diagnose_readonly(repo_path, &self.config)
    }

    /// Explain a Git command through the `InferenceBackend` seam.
    pub fn explain_command(
        &self,
        cmd: &str,
        state: Option<&RepoState>,
    ) -> Result<String, TsugiError> {
        self.inference.explain(cmd, state, &self.config)
    }

    /// Explain a Git command while streaming token deltas through the `InferenceBackend` seam.
    pub fn explain_command_streaming(
        &self,
        cmd: &str,
        state: Option<&RepoState>,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<String, TsugiError> {
        self.inference
            .explain_streaming(cmd, state, &self.config, on_delta)
    }

    /// Return the latest pending snapshot recorded for `repo_path`.
    pub fn latest_snapshot(&self, repo_path: &Path) -> Result<Option<SnapshotRecord>, TsugiError> {
        self.vault.get_latest_snapshot_for_repo(repo_path)
    }

    /// Create a labelled safety checkpoint without callers constructing dummy `ResolutionPlan`s.
    pub fn create_checkpoint(
        &self,
        repo_path: &Path,
        label: &str,
        risk_tier: RiskTier,
    ) -> Result<SnapshotRecord, TsugiError> {
        let plan = ResolutionPlan {
            root_cause: label.to_string(),
            risk_tier,
            execution_steps: vec![ExecutionStep {
                cmd: "git status".to_string(),
                explanation: label.to_string(),
                requires_confirmation: false,
            }],
            rollback_cmd: "tsugi undo".to_string(),
            source: PlanSource::Tier0,
            confidence: 1.0,
        };
        self.vault.checkpoint(repo_path, &plan)
    }

    /// Restore a specific snapshot record via `SafetyVault`.
    pub fn rollback_to_snapshot(
        &self,
        repo_path: &Path,
        snapshot: &SnapshotRecord,
    ) -> Result<(), TsugiError> {
        self.vault.rollback_snapshot(repo_path, snapshot)
    }

    /// Persist a conversational REPL turn scoped to `repo_path`.
    pub fn save_session_turn(
        &self,
        repo_path: &Path,
        turn: &SessionTurn,
    ) -> Result<(), TsugiError> {
        self.vault.save_session_turn(repo_path, turn)
    }

    /// Load up to `limit` most recent persisted REPL turns for `repo_path` (oldest-first).
    pub fn recent_session_turns(
        &self,
        repo_path: &Path,
        limit: usize,
    ) -> Result<Vec<SessionTurn>, TsugiError> {
        self.vault.recent_session_turns(repo_path, limit)
    }

    /// Clear persisted REPL conversation history for `repo_path`.
    pub fn clear_session_turns(&self, repo_path: &Path) -> Result<usize, TsugiError> {
        self.vault.clear_session_turns(repo_path)
    }

    /// Execute the transactional batch conflict resolution workflow without exposing `SafetyVault`.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve_conflicts_batch<FTree, FFallback, FConfirm, E>(
        &self,
        repo_path: &Path,
        state: &RepoState,
        tree_conflicts: &[crate::types::ConflictEntry],
        batch_targets: &[crate::types::ConflictEntry],
        auto_confirm: bool,
        on_tree_conflicts: FTree,
        on_synthesis_fallback: FFallback,
        on_confirm_batch: FConfirm,
    ) -> Result<crate::merge_resolver::BatchTransactionOutcome, E>
    where
        FTree: FnMut(&[crate::types::ConflictEntry]) -> Result<usize, E>,
        FFallback: FnMut(&[crate::types::ConflictEntry], &TsugiError) -> Result<usize, E>,
        FConfirm: FnMut(&crate::merge_resolver::BatchSynthesisPlan) -> Result<bool, E>,
        E: From<TsugiError>,
    {
        crate::merge_resolver::run_batch_conflict_transaction(
            repo_path,
            state,
            tree_conflicts,
            batch_targets,
            &self.vault,
            &self.config,
            auto_confirm,
            on_tree_conflicts,
            on_synthesis_fallback,
            on_confirm_batch,
        )
    }

    /// Execute a permissioned, escalated-only non-Git file edit & verification session under
    /// `SafetyVault` checkpoint/rollback protection.
    pub fn run_permissioned_edit_session<F>(
        &self,
        repo_path: &Path,
        user_intent: &str,
        allow_edit: bool,
        history: &[SessionTurn],
        confirm_fn: F,
    ) -> Result<EditSessionOutcome, TsugiError>
    where
        F: FnOnce(&EditSessionSummary) -> Result<bool, TsugiError>,
    {
        if !(self.config.allow_escalated_file_edits || allow_edit) {
            return Err(TsugiError::PolicyViolation(
                "Non-Git file edit mode is disabled; pass `--allow-edit` or set `allow_escalated_file_edits: true`".to_string(),
            ));
        }

        let endpoint = select_escalation_endpoint(&self.config).ok_or_else(|| {
            TsugiError::PolicyViolation(
                "Non-Git file edit mode requires an escalated model endpoint (local 1.5B cannot edit files)".to_string(),
            )
        })?;

        let state = self.probe(repo_path)?;
        if matches!(state.head, HeadState::Unborn { .. }) {
            return Err(TsugiError::PolicyViolation(
                "Non-Git file edit mode requires at least one commit so SafetyVault can snapshot/rollback safely".to_string(),
            ));
        }

        let budgets = resolve_inference_budgets(&InferenceRoute::Escalated(endpoint.clone()), &self.config);
        let audit_plan = make_edit_audit_plan(user_intent, None);
        let snapshot = self.vault.checkpoint(repo_path, &audit_plan)?;

        let mut pre_edit_contents: BTreeMap<String, Option<String>> = BTreeMap::new();
        let mut non_conflicted_edit_files: BTreeSet<String> = BTreeSet::new();
        let mut all_edit_files: BTreeSet<String> = BTreeSet::new();
        let mut assistant_notes: Vec<String> = Vec::new();

        let initial_prompt = build_edit_session_prompt(
            repo_path,
            &state,
            user_intent,
            history,
            budgets.fact_sheet_char_limit,
            budgets.history_limit,
        );

        if let Err(e) = run_edit_tool_loop(
            repo_path,
            &endpoint,
            initial_prompt,
            budgets.max_agent_steps,
            budgets.merge_generation_tokens,
            budgets.inspect_char_limit,
            &self.config,
            &mut pre_edit_contents,
            &mut non_conflicted_edit_files,
            &mut all_edit_files,
            &mut assistant_notes,
        ) {
            let _ = self.vault.rollback_snapshot(repo_path, &snapshot);
            return Err(e);
        }

        if all_edit_files.is_empty() {
            self.vault.rollback_snapshot(repo_path, &snapshot)?;
            let note = if assistant_notes.is_empty() {
                "No file changes were made.".to_string()
            } else {
                assistant_notes.join("\n")
            };
            return Ok(EditSessionOutcome::NoChanges { note });
        }

        let mut modified_files: Vec<String> = all_edit_files.iter().cloned().collect();
        let mut verify_targets =
            detect_targeted_verifications(repo_path, &modified_files, &self.config);
        let mut executed_cmds: Vec<String> = modified_files
            .iter()
            .map(|p| format!("edit:{p}"))
            .collect();

        let mut verification_command: Option<String> = None;
        let mut verification_passed = true;
        let mut verification_output_tail: Option<String> = None;
        let mut repair_iterations_used = 0usize;

        if !verify_targets.is_empty() {
            let mut verify_summary = format_verification_targets_summary(&verify_targets);
            executed_cmds.push(format!("verify:{verify_summary}"));
            let (passed, mut active_cmd_label, mut last_outcome) =
                match run_verification_targets(&verify_targets) {
                    Ok(res) => res,
                    Err(e) => {
                        let _ = self.vault.rollback_snapshot(repo_path, &snapshot);
                        let _ = self.vault.record_execution(
                            &repo_path.to_string_lossy(),
                            user_intent,
                            &audit_plan,
                            &executed_cmds,
                            false,
                            Some(&snapshot.id),
                        );
                        return Err(e);
                    }
                };

            if passed {
                verification_command = Some(verify_summary);
                let tail = last_outcome.combined_output_tail(budgets.verify_tail_char_limit);
                if !last_outcome.stdout.trim().is_empty() || !last_outcome.stderr.trim().is_empty()
                {
                    verification_output_tail = Some(tail);
                }
            } else {
                verification_passed = false;
                let max_iters = self.config.effective_repair_iterations();
                for iter in 1..=max_iters {
                    let repair_prompt = format!(
                        "USER_REQUEST: {}\nVERIFICATION_COMMAND: {}\nEXIT_CODE: {:?}\nREPAIR_ITERATION: {}/{}\n\n\
EDITED_FILES_SO_FAR:\n{}\n\n\
VERIFICATION_OUTPUT:\n{}\n\n\
Inspect the failure, fix issues using `patch_repo_file` or `write_repo_file`, and call `finish_repair` when ready to re-verify.",
                        user_intent,
                        active_cmd_label,
                        last_outcome.exit_code,
                        iter,
                        max_iters,
                        modified_files.join(", "),
                        last_outcome.combined_output_tail(budgets.verify_tail_char_limit),
                    );

                    if let Err(e) = run_edit_tool_loop(
                        repo_path,
                        &endpoint,
                        repair_prompt,
                        EDIT_REPAIR_MAX_TOOL_TURNS,
                        budgets.merge_generation_tokens,
                        budgets.inspect_char_limit,
                        &self.config,
                        &mut pre_edit_contents,
                        &mut non_conflicted_edit_files,
                        &mut all_edit_files,
                        &mut assistant_notes,
                    ) {
                        let _ = self.vault.rollback_snapshot(repo_path, &snapshot);
                        let _ = self.vault.record_execution(
                            &repo_path.to_string_lossy(),
                            user_intent,
                            &audit_plan,
                            &executed_cmds,
                            false,
                            Some(&snapshot.id),
                        );
                        return Err(e);
                    }

                    modified_files = all_edit_files.iter().cloned().collect();
                    let next_targets =
                        detect_targeted_verifications(repo_path, &modified_files, &self.config);
                    if !next_targets.is_empty() {
                        verify_targets = next_targets;
                        verify_summary = format_verification_targets_summary(&verify_targets);
                    }
                    executed_cmds.push(format!("verify:{verify_summary}"));

                    let (next_passed, next_label, next_outcome) =
                        match run_verification_targets(&verify_targets) {
                            Ok(res) => res,
                            Err(e) => {
                                let _ = self.vault.rollback_snapshot(repo_path, &snapshot);
                                let _ = self.vault.record_execution(
                                    &repo_path.to_string_lossy(),
                                    user_intent,
                                    &audit_plan,
                                    &executed_cmds,
                                    false,
                                    Some(&snapshot.id),
                                );
                                return Err(e);
                            }
                        };
                    active_cmd_label = next_label;
                    last_outcome = next_outcome;

                    if next_passed {
                        verification_passed = true;
                        verification_command = Some(verify_summary);
                        repair_iterations_used = iter;
                        if !last_outcome.stdout.trim().is_empty()
                            || !last_outcome.stderr.trim().is_empty()
                        {
                            verification_output_tail = Some(
                                last_outcome.combined_output_tail(budgets.verify_tail_char_limit),
                            );
                        }
                        break;
                    }
                }

                if !verification_passed {
                    let _ = self.vault.rollback_snapshot(repo_path, &snapshot);
                    let _ = self.vault.record_execution(
                        &repo_path.to_string_lossy(),
                        user_intent,
                        &audit_plan,
                        &executed_cmds,
                        false,
                        Some(&snapshot.id),
                    );
                    return Err(TsugiError::ExecutionFailed {
                        cmd: active_cmd_label,
                        reason: format!(
                            "Verification failed after {max_iters} repair iteration(s); SafetyVault rolled back all changes.\n{}",
                            last_outcome.combined_output_tail(budgets.verify_tail_char_limit)
                        ),
                    });
                }
            }
        }

        let mut file_summaries = Vec::with_capacity(all_edit_files.len());
        for path in &all_edit_files {
            let full = repo_path.join(path);
            let current = std::fs::read_to_string(&full).unwrap_or_default();
            let pre = pre_edit_contents.get(path).and_then(|o| o.as_deref());
            let created = pre.is_none();
            let diff_preview = build_edit_diff_preview(pre, &current);
            file_summaries.push(EditFileSummary {
                path: path.clone(),
                created,
                diff_preview,
            });
        }

        let summary = EditSessionSummary {
            user_intent: user_intent.to_string(),
            endpoint_model: endpoint.model.clone(),
            files: file_summaries,
            verification_command: verification_command.clone(),
            verification_passed,
            verification_output_tail,
            repair_iterations_used,
            assistant_note: if assistant_notes.is_empty() {
                None
            } else {
                Some(assistant_notes.join("\n"))
            },
        };

        let final_audit_plan =
            make_edit_audit_plan(user_intent, verification_command.as_deref());

        let approved = match confirm_fn(&summary) {
            Ok(yes) => yes,
            Err(e) => {
                let _ = self.vault.rollback_snapshot(repo_path, &snapshot);
                let _ = self.vault.record_execution(
                    &repo_path.to_string_lossy(),
                    user_intent,
                    &final_audit_plan,
                    &executed_cmds,
                    false,
                    Some(&snapshot.id),
                );
                return Err(e);
            }
        };

        if !approved {
            self.vault.rollback_snapshot(repo_path, &snapshot)?;
            let _ = self.vault.record_execution(
                &repo_path.to_string_lossy(),
                user_intent,
                &final_audit_plan,
                &executed_cmds,
                false,
                Some(&snapshot.id),
            );
            return Ok(EditSessionOutcome::RolledBack { summary });
        }

        self.vault.record_execution(
            &repo_path.to_string_lossy(),
            user_intent,
            &final_audit_plan,
            &executed_cmds,
            true,
            Some(&snapshot.id),
        )?;

        Ok(EditSessionOutcome::Applied { summary })
    }

    /// Access the underlying SafetyVault directly.
    #[deprecated(note = "Use TsugiEngine checkpoint/snapshot/undo/resolve_conflicts_batch methods instead")]
    pub fn vault(&self) -> &SafetyVault {
        &self.vault
    }

    /// Access the active engine configuration.
    pub fn config(&self) -> &TsugiConfig {
        &self.config
    }
}

fn task_kind_for_state(state: &RepoState) -> EscalationTaskKind {
    if state.conflicts.len() > 1 {
        EscalationTaskKind::MultiFileMerge
    } else if !state.conflicts.is_empty() {
        EscalationTaskKind::SemanticConflict
    } else {
        EscalationTaskKind::AgentPlanning
    }
}

fn is_shell_syntax_policy_error(err: &TsugiError) -> bool {
    matches!(
        err,
        TsugiError::PolicyViolation(msg)
            if msg.contains("forbidden shell operator") || msg.contains("invalid quoting")
    )
}

fn make_edit_audit_plan(user_intent: &str, verify_cmd: Option<&str>) -> ResolutionPlan {
    let preview: String = user_intent.split_whitespace().collect::<Vec<_>>().join(" ");
    let clipped: String = preview.chars().take(80).collect();
    ResolutionPlan {
        root_cause: format!("Permissioned edit session: {clipped}"),
        risk_tier: RiskTier::MutatingSafe,
        execution_steps: vec![ExecutionStep {
            cmd: verify_cmd
                .map(|c| format!("escalated file edits + verify `{c}`"))
                .unwrap_or_else(|| "escalated file edits".to_string()),
            explanation: "Bounded escalated file edits under SafetyVault snapshot protection".to_string(),
            requires_confirmation: true,
        }],
        rollback_cmd: "tsugi undo".to_string(),
        source: PlanSource::LlmPrimary,
        confidence: 1.0,
    }
}

fn build_edit_session_prompt(
    repo_path: &Path,
    state: &RepoState,
    user_intent: &str,
    history: &[SessionTurn],
    fact_sheet_limit: usize,
    history_limit: usize,
) -> String {
    let mut sections = Vec::new();
    let rules = crate::read_tools::format_repo_rules_section(repo_path, 4_000);
    if !rules.is_empty() {
        sections.push(rules.trim_end().to_string());
    }
    sections.push(state.to_fact_sheet_expanded(fact_sheet_limit));

    if !history.is_empty() && history_limit > 0 {
        let start = history.len().saturating_sub(history_limit);
        let mut hist_lines = vec!["PREVIOUS_TURNS:".to_string()];
        for turn in &history[start..] {
            hist_lines.push(format!("- USER: {}", turn.user_prompt));
            hist_lines.push(format!("  ASSISTANT: {}", turn.assistant_response));
        }
        sections.push(hist_lines.join("\n"));
    }

    sections.push(format!(
        "USER_REQUEST:\n{}\n\nInspect relevant files with read-only tools, make bounded edits with `patch_repo_file` or `write_repo_file`, and call `finish_repair` when ready for verification (or reply in plain text if no file edits are needed).",
        user_intent.trim()
    ));

    sections.join("\n\n")
}

#[allow(clippy::too_many_arguments)]
fn run_edit_tool_loop(
    repo_path: &Path,
    endpoint: &EscalatedEndpoint,
    initial_prompt: String,
    max_turns: usize,
    max_tokens: usize,
    inspect_char_limit: usize,
    config: &TsugiConfig,
    pre_edit_contents: &mut BTreeMap<String, Option<String>>,
    non_conflicted_edit_files: &mut BTreeSet<String>,
    all_edit_files: &mut BTreeSet<String>,
    assistant_notes: &mut Vec<String>,
) -> Result<(), TsugiError> {
    let empty_conflicted_set: BTreeSet<String> = BTreeSet::new();
    let mut conversation = vec![ToolTurnMessage::User(initial_prompt)];

    for _turn in 0..max_turns.max(1) {
        let resp = query_merge_or_repair_tools(
            endpoint,
            ESCALATED_EDIT_SYSTEM_PROMPT,
            &conversation,
            max_tokens,
            config,
        )?;
        if let Some(ref txt) = resp.text {
            let trimmed = txt.trim();
            if !trimmed.is_empty() {
                assistant_notes.push(trimmed.to_string());
            }
        }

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
            let (content, is_error, is_finish) = match parse_repair_tool_call(call) {
                Ok(action) => {
                    match &action {
                        RepairToolAction::WriteRepoFile { path, .. }
                        | RepairToolAction::PatchRepoFile { path, .. } => {
                            let norm = path.trim().replace('\\', "/");
                            if !pre_edit_contents.contains_key(&norm)
                                && let Ok(target) =
                                    guardrail::validate_repo_relative_path(repo_path, path)
                            {
                                pre_edit_contents
                                    .insert(norm, std::fs::read_to_string(&target).ok());
                            }
                        }
                        RepairToolAction::FinishRepair { summary } => {
                            let trimmed = summary.trim();
                            if !trimmed.is_empty() {
                                assistant_notes.push(trimmed.to_string());
                            }
                        }
                        _ => {}
                    }
                    execute_repair_tool_action(
                        repo_path,
                        action,
                        &empty_conflicted_set,
                        non_conflicted_edit_files,
                        all_edit_files,
                        inspect_char_limit,
                    )
                }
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

    Ok(())
}

fn build_edit_diff_preview(before: Option<&str>, after: &str) -> Vec<String> {
    let Some(orig) = before else {
        return after
            .lines()
            .take(40)
            .map(|l| format!("+ {l}"))
            .collect();
    };

    let before_lines: Vec<&str> = orig.lines().collect();
    let after_lines: Vec<&str> = after.lines().collect();

    let mut prefix = 0usize;
    while prefix < before_lines.len()
        && prefix < after_lines.len()
        && before_lines[prefix] == after_lines[prefix]
    {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix < (before_lines.len() - prefix)
        && suffix < (after_lines.len() - prefix)
        && before_lines[before_lines.len() - 1 - suffix]
            == after_lines[after_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let mut preview = Vec::new();
    for line in &before_lines[prefix..before_lines.len() - suffix] {
        preview.push(format!("- {line}"));
    }
    for line in &after_lines[prefix..after_lines.len() - suffix] {
        preview.push(format!("+ {line}"));
    }
    if preview.is_empty() && orig != after {
        return crate::merge_resolver::format_conflict_diff_preview(orig, after);
    }
    preview.truncate(40);
    preview
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::MockInferenceBackend;
    use crate::executor::CapturingObserver;
    use tempfile::TempDir;

    #[test]
    fn test_tsugi_engine_end_to_end_with_tier0() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();

        // Create an initial commit so HEAD exists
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

        let db_path = tmp.path().join("ledger.sqlite");
        let vault = SafetyVault::open(&db_path).unwrap();
        // Model is offline/not ready -> tier0 offline fallback
        let inference = Box::new(MockInferenceBackend::with_default_test_plan().with_ready(false));
        let config = TsugiConfig::default();

        let engine = TsugiEngine::with_components(config, vault, inference);

        // Probe repository
        let state = engine.probe(tmp.path()).unwrap();
        assert!(matches!(
            state.head,
            crate::types::HeadState::Attached { .. }
        ));

        // Plan fix using Tier-0 pattern matching (unstage intent as offline fallback)
        let plan_outcome = engine.plan(&state, "unstage").unwrap();
        assert!(matches!(plan_outcome, PlanOutcome::Ready(_)));

        if let PlanOutcome::Ready(plan) = plan_outcome {
            assert_eq!(plan.source, crate::types::PlanSource::Tier0);
            let observer = CapturingObserver::new(true);
            #[allow(deprecated)]
            let executed = engine
                .execute(tmp.path(), &plan, "unstage", &observer)
                .unwrap();
            assert!(!executed.is_empty());

            let history = engine
                .history(Some(&tmp.path().to_string_lossy()), 10)
                .unwrap();
            assert_eq!(history.len(), 1);
            assert_eq!(history[0].user_intent, "unstage");
        }
    }

    #[test]
    fn test_tsugi_engine_pure_llm_first_and_tier0_offline_fallback() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();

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

        let db_path = tmp.path().join("ledger.sqlite");
        let vault = SafetyVault::open(&db_path).unwrap();
        let inference = Box::new(MockInferenceBackend::with_default_test_plan().with_ready(true));
        let config = TsugiConfig::default();

        let engine = TsugiEngine::with_components(config, vault, inference);
        let state = engine.probe(tmp.path()).unwrap();

        // With LLM ready and a non-empty natural-language intent, pure LLM-first routes to LLM
        let llm_outcome = engine.plan(&state, "unstage").unwrap();
        match llm_outcome {
            PlanOutcome::Ready(plan) => {
                assert_eq!(plan.source, crate::types::PlanSource::LlmPrimary);
                assert_eq!(plan.root_cause, "Mock resolution");
            }
            other => panic!("Expected LLM Ready outcome, got {:?}", other),
        }

        // Bare zero-intent on detached HEAD still resolves via Tier-0 without invoking LLM
        repo.set_head_detached(repo.head().unwrap().target().unwrap())
            .unwrap();
        let detached_state = engine.probe(tmp.path()).unwrap();
        let bare_outcome = engine.plan(&detached_state, "").unwrap();
        match bare_outcome {
            PlanOutcome::Ready(plan) => assert_eq!(plan.source, crate::types::PlanSource::Tier0),
            other => panic!("Expected Tier-0 Ready outcome for bare fix, got {:?}", other),
        }
    }

    #[test]
    fn test_plan_agentic_reply_and_post_clarification_fallback() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        let file_path = tmp.path().join("a.txt");
        std::fs::write(&file_path, "base\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("a.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@test.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Initial", &tree, &[])
            .unwrap();

        let db_path = tmp.path().join("ledger.sqlite");
        let vault = SafetyVault::open(&db_path).unwrap();

        // 1. Direct REPLY outcome
        let inference_reply = Box::new(
            MockInferenceBackend::with_default_test_plan().with_agent_sequence(vec![
                AgentDecision::Reply {
                    thought: "Already up to date".to_string(),
                    reply: "Branch 'main' is already up to date with 'develop'.".to_string(),
                },
            ]),
        );
        let engine_reply = TsugiEngine::with_components(
            TsugiConfig::default(),
            vault,
            inference_reply,
        );
        match engine_reply
            .plan_agentic(tmp.path(), "merge develop into main", &[])
            .unwrap()
        {
            AgentPlanOutcome::Reply { reply, .. } => {
                assert!(reply.contains("already up to date"));
            }
            other => panic!("Expected Reply, got {other:?}"),
        }

        // 2. Post-clarification must NEVER return ClarificationNeeded even if backend tries
        let db_path2 = tmp.path().join("ledger2.sqlite");
        let vault2 = SafetyVault::open(&db_path2).unwrap();
        let inference_clar = Box::new(
            MockInferenceBackend::with_default_test_plan().with_agent_sequence(vec![
                AgentDecision::AskClarification {
                    thought: "Looping question".to_string(),
                    question: "Repeat?".to_string(),
                },
            ]),
        );
        let engine_clar =
            TsugiEngine::with_components(TsugiConfig::default(), vault2, inference_clar);
        let clar = ClarificationContext {
            question: "Should I stash?".to_string(),
            answer: "Tree is clean".to_string(),
        };
        match engine_clar
            .plan_agentic_after_clarification(tmp.path(), "merge develop into main", &clar, &[])
            .unwrap()
        {
            AgentPlanOutcome::Ready { plan, .. } => {
                assert_eq!(plan.root_cause, "Mock resolution");
            }
            other => panic!("Expected Ready fallback after clarification, got {other:?}"),
        }
    }

    #[test]
    fn test_execute_split_ignores_pre_staged_unrelated_files() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();

        let init_file = tmp.path().join("init.txt");
        std::fs::write(&init_file, "init\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("init.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@test.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Initial commit", &tree, &[])
            .unwrap();

        // User already staged docs/api.md BEFORE running split across two clusters
        std::fs::create_dir_all(tmp.path().join("docs")).unwrap();
        std::fs::write(tmp.path().join("docs/api.md"), "# API\n").unwrap();
        std::fs::create_dir_all(tmp.path().join("crates/tsugi-core")).unwrap();
        std::fs::write(tmp.path().join("crates/tsugi-core/lib.rs"), "// core\n").unwrap();
        index.add_path(Path::new("docs/api.md")).unwrap();
        index.write().unwrap();

        // Set git user config so CLI git commit works inside tmp repo
        std::process::Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["config", "user.email", "test@test.com"])
            .current_dir(tmp.path())
            .output()
            .unwrap();

        let db_tmp = TempDir::new().unwrap();
        let vault = SafetyVault::open(&db_tmp.path().join("ledger.sqlite")).unwrap();
        let engine = TsugiEngine::with_components(
            TsugiConfig::default(),
            vault,
            Box::new(MockInferenceBackend::with_default_test_plan()),
        );

        let plan = engine
            .plan_split(tmp.path())
            .expect("plan split should succeed");
        assert_eq!(plan.commits.len(), 2);

        let observer = CapturingObserver::new(true);
        let executed = engine
            .execute_split(tmp.path(), &plan, &observer)
            .expect("split with pre-staged files should succeed cleanly");
        assert_eq!(executed.len(), 2);
    }

    #[test]
    fn test_tsugi_engine_fallback_to_inference_backend() {
        let tmp = TempDir::new().unwrap();
        let _repo = git2::Repository::init(tmp.path()).unwrap();

        let db_path = tmp.path().join("ledger.sqlite");
        let vault = SafetyVault::open(&db_path).unwrap();
        let inference = Box::new(MockInferenceBackend::with_default_test_plan());
        let config = TsugiConfig {
            primary_model_path: Some(tmp.path().join("dummy.gguf")),
            ..Default::default()
        };

        let engine = TsugiEngine::with_components(config, vault, inference);
        let state = engine.probe(tmp.path()).unwrap();

        // Pass a query that Tier-0 doesn't match so it calls mock inference
        let plan_outcome = engine.plan(&state, "unusual custom problem").unwrap();
        // Since dummy.gguf doesn't exist, check_setup() reports SetupNeeded or Ready
        // If SetupNeeded, outcome is SetupNeeded
        assert!(matches!(
            plan_outcome,
            PlanOutcome::Ready(_) | PlanOutcome::SetupNeeded
        ));
    }

    #[test]
    fn test_tsugi_engine_plan_and_execute_split() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();

        // 1. Initial commit
        let init_file = tmp.path().join("init.txt");
        std::fs::write(&init_file, "init\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("init.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@test.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Initial commit", &tree, &[])
            .unwrap();
        std::process::Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["config", "user.email", "test@test.com"])
            .current_dir(tmp.path())
            .output()
            .unwrap();

        // 2. Add two files across two distinct subsystems
        let doc_dir = tmp.path().join("docs");
        std::fs::create_dir_all(&doc_dir).unwrap();
        std::fs::write(doc_dir.join("api.md"), "# API\n").unwrap();

        let core_dir = tmp.path().join("crates").join("tsugi-core");
        std::fs::create_dir_all(&core_dir).unwrap();
        std::fs::write(core_dir.join("lib.rs"), "// core\n").unwrap();

        let db_tmp = TempDir::new().unwrap();
        let db_path = db_tmp.path().join("ledger.sqlite");
        let vault = SafetyVault::open(&db_path).unwrap();
        let inference = Box::new(MockInferenceBackend::with_default_test_plan());
        let config = TsugiConfig::default();
        let engine = TsugiEngine::with_components(config, vault, inference);

        // 3. Plan split (should match Tier-0)
        let plan = engine
            .plan_split(tmp.path())
            .expect("plan split should succeed");
        assert_eq!(plan.commits.len(), 2);

        // 4. Execute split
        let observer = CapturingObserver::new(true);
        let executed = engine
            .execute_split(tmp.path(), &plan, &observer)
            .expect("execute split");
        assert_eq!(executed.len(), 2);

        // 5. Verify commits in git
        let head = repo.head().unwrap();
        let latest_commit = head.peel_to_commit().unwrap();
        assert_eq!(latest_commit.parent_count(), 1);

        // 6. Test undo: should revert the split
        let undo_res = engine.undo(tmp.path()).expect("undo split");
        assert!(undo_res.is_some());
    }

    #[test]
    fn test_plan_split_prefers_llm_over_tier0_when_ready() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();

        let init_file = tmp.path().join("init.txt");
        std::fs::write(&init_file, "init\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("init.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@test.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Initial commit", &tree, &[])
            .unwrap();
        std::process::Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["config", "user.email", "test@test.com"])
            .current_dir(tmp.path())
            .output()
            .unwrap();

        // Create files that Tier-0 *could* partition by path, verifying LLM takes precedence
        std::fs::create_dir_all(tmp.path().join("docs")).unwrap();
        std::fs::write(tmp.path().join("docs/api.md"), "# API\n").unwrap();
        std::fs::create_dir_all(tmp.path().join("crates/tsugi-core")).unwrap();
        std::fs::write(tmp.path().join("crates/tsugi-core/lib.rs"), "// core\n").unwrap();

        let llm_plan = SplitCommitPlan {
            summary: "LLM grouped related API code and docs".to_string(),
            commits: vec![crate::types::ProposedCommit {
                commit_type: "feat".to_string(),
                scope: Some("api".to_string()),
                message: "feat(api): add core API and documentation".to_string(),
                explanation: "Code and docs implement the same API feature.".to_string(),
                files: vec![
                    "crates/tsugi-core/lib.rs".to_string(),
                    "docs/api.md".to_string(),
                ],
            }],
            unassigned_files: Vec::new(),
        };

        let db_tmp = TempDir::new().unwrap();
        let vault = SafetyVault::open(&db_tmp.path().join("ledger.sqlite")).unwrap();
        let inference = Box::new(
            MockInferenceBackend::with_default_test_plan().with_split_plan(llm_plan.clone()),
        );
        let engine = TsugiEngine::with_components(TsugiConfig::default(), vault, inference);

        let plan = engine
            .plan_split(tmp.path())
            .expect("LLM split should succeed");
        assert_eq!(plan.summary, llm_plan.summary);
        assert_eq!(plan.commits.len(), 1);
        assert_eq!(
            plan.commits[0].message,
            "feat(api): add core API and documentation"
        );
    }

    #[test]
    fn test_plan_agentic_inspect_then_plan() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        let file_path = tmp.path().join("hello.txt");
        std::fs::write(&file_path, "base\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("hello.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@test.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Initial", &tree, &[])
            .unwrap();

        let db_path = tmp.path().join("ledger.sqlite");
        let vault = SafetyVault::open(&db_path).unwrap();
        let final_plan = ResolutionPlan {
            root_cause: "Inspected history and confirmed clean branch".to_string(),
            risk_tier: RiskTier::ReadOnly,
            execution_steps: vec![crate::types::ExecutionStep {
                cmd: "git status".to_string(),
                explanation: "Verify clean state".to_string(),
                requires_confirmation: false,
            }],
            rollback_cmd: "git status".to_string(),
            source: crate::types::PlanSource::LlmPrimary,
            confidence: 0.95,
        };
        let inference = Box::new(
            MockInferenceBackend::with_default_test_plan().with_agent_sequence(vec![
                AgentDecision::Inspect {
                    thought: "Need commit log and status".to_string(),
                    cmds: vec![
                        "git log --oneline -n 5".to_string(),
                        "git reset --hard HEAD".to_string(), // Must be blocked by read-only inspect guard
                    ],
                },
                AgentDecision::Plan(final_plan),
            ]),
        );

        let engine = TsugiEngine::with_components(TsugiConfig::default(), vault, inference);
        let outcome = engine
            .plan_agentic(tmp.path(), "inspect recent history carefully", &[])
            .expect("agentic planning should succeed");

        match outcome {
            AgentPlanOutcome::Ready { plan, observations } => {
                assert_eq!(
                    plan.root_cause,
                    "Inspected history and confirmed clean branch"
                );
                assert_eq!(observations.len(), 2);
                assert!(observations[0].output.contains("Initial"));
                assert!(observations[1].output.contains("blocked by read-only"));
            }
            other => panic!("Expected Ready outcome, got {:?}", other),
        }
    }

    #[test]
    fn test_execute_with_recovery_preserves_partial_commands_and_inspects() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        let file_path = tmp.path().join("a.txt");
        std::fs::write(&file_path, "base\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("a.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Initial", &tree, &[])
            .unwrap();

        let db_path = tmp.path().join("ledger.sqlite");
        let vault = SafetyVault::open(&db_path).unwrap();

        let recovery_plan = ResolutionPlan {
            root_cause: "Recovered after branch check".to_string(),
            risk_tier: RiskTier::ReadOnly,
            execution_steps: vec![crate::types::ExecutionStep {
                cmd: "git status".to_string(),
                explanation: "Verify repo state".to_string(),
                requires_confirmation: false,
            }],
            rollback_cmd: "git status".to_string(),
            source: crate::types::PlanSource::LlmPrimary,
            confidence: 0.9,
        };

        let inference = Box::new(
            MockInferenceBackend::with_default_test_plan().with_agent_sequence(vec![
                AgentDecision::Inspect {
                    thought: "Inspect existing branches".to_string(),
                    cmds: vec!["git branch -a".to_string()],
                },
                AgentDecision::Plan(recovery_plan),
            ]),
        );

        let engine = TsugiEngine::with_components(TsugiConfig::default(), vault, inference);
        let failing_plan = ResolutionPlan {
            root_cause: "Multi-step failing plan".to_string(),
            risk_tier: RiskTier::MutatingSafe,
            execution_steps: vec![
                crate::types::ExecutionStep {
                    cmd: "git status".to_string(),
                    explanation: "First succeeds".to_string(),
                    requires_confirmation: false,
                },
                crate::types::ExecutionStep {
                    cmd: "git switch nonexistent-branch-xyz".to_string(),
                    explanation: "Second fails".to_string(),
                    requires_confirmation: false,
                },
            ],
            rollback_cmd: "git status".to_string(),
            source: crate::types::PlanSource::Tier0,
            confidence: 1.0,
        };

        let observer = CapturingObserver::new(true);
        let outcome = engine
            .execute_with_recovery(tmp.path(), &failing_plan, "switch branch", &observer)
            .expect("recovery should succeed");

        match outcome {
            RecoveryExecutionOutcome::Recovered {
                initial_commands,
                recovery_commands,
                ..
            } => {
                assert_eq!(initial_commands, vec!["git status".to_string()]);
                assert_eq!(recovery_commands, vec!["git status".to_string()]);
            }
            other => panic!("Expected Recovered outcome, got {:?}", other),
        }
    }

    #[test]
    fn test_plan_agentic_self_corrects_semicolon_chain_via_observation() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        let file_path = tmp.path().join("a.txt");
        std::fs::write(&file_path, "base\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("a.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Initial", &tree, &[])
            .unwrap();

        let bad_plan = ResolutionPlan {
            root_cause: "Stale merge command".to_string(),
            risk_tier: RiskTier::MutatingSafe,
            execution_steps: vec![crate::types::ExecutionStep {
                cmd: "git checkout develop ; git merge main".to_string(),
                explanation: "Bad chained command".to_string(),
                requires_confirmation: false,
            }],
            rollback_cmd: "git status".to_string(),
            source: crate::types::PlanSource::LlmPrimary,
            confidence: 0.9,
        };
        let fixed_plan = ResolutionPlan {
            root_cause: "Push branch to origin".to_string(),
            risk_tier: RiskTier::MutatingSafe,
            execution_steps: vec![crate::types::ExecutionStep {
                cmd: "git push origin main".to_string(),
                explanation: "Push local commits".to_string(),
                requires_confirmation: false,
            }],
            rollback_cmd: "git status".to_string(),
            source: crate::types::PlanSource::LlmPrimary,
            confidence: 0.95,
        };

        let db_path = tmp.path().join("ledger.sqlite");
        let vault = SafetyVault::open(&db_path).unwrap();
        let inference = Box::new(
            MockInferenceBackend::with_default_test_plan().with_agent_sequence(vec![
                AgentDecision::Plan(bad_plan),
                AgentDecision::Plan(fixed_plan),
            ]),
        );
        let engine = TsugiEngine::with_components(TsugiConfig::default(), vault, inference);

        let history = vec![SessionTurn {
            user_prompt: "merge develop into main".to_string(),
            assistant_response: "Merged develop".to_string(),
            executed: true,
            commands_executed: vec!["git checkout main".to_string()],
            outcome_note: None,
        }];
        let outcome = engine
            .plan_agentic(tmp.path(), "push this branch", &history)
            .expect("agentic loop should self-correct semicolon error");

        match outcome {
            AgentPlanOutcome::Ready { plan, observations } => {
                assert_eq!(plan.execution_steps[0].cmd, "git push origin main");
                assert_eq!(observations.len(), 1);
                assert!(observations[0].output.contains("forbidden shell operator"));
            }
            other => panic!("Expected Ready outcome, got {:?}", other),
        }
    }

    #[test]
    fn test_plan_split_reconciles_partial_llm_plan() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();

        let init_file = tmp.path().join("init.txt");
        std::fs::write(&init_file, "init\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("init.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Initial commit", &tree, &[])
            .unwrap();

        std::fs::create_dir_all(tmp.path().join("crates/tsugi-cli/src")).unwrap();
        std::fs::create_dir_all(tmp.path().join("crates/tsugi-core/src")).unwrap();
        std::fs::create_dir_all(tmp.path().join("grammars")).unwrap();
        std::fs::write(tmp.path().join("crates/tsugi-cli/src/lib.rs"), "// lib\n").unwrap();
        std::fs::write(
            tmp.path().join("crates/tsugi-core/src/engine.rs"),
            "// engine\n",
        )
        .unwrap();
        std::fs::write(tmp.path().join("grammars/tsugi_split.gbnf"), "# gbnf\n").unwrap();
        std::fs::write(tmp.path().join("debug.log"), "noise\n").unwrap();

        // Simulate LLM backend returning only 1 of the 3 non-scratch files
        let partial_plan = crate::types::SplitCommitPlan {
            summary: "CLI update".to_string(),
            commits: vec![crate::types::ProposedCommit {
                commit_type: "feat".to_string(),
                scope: Some("cli".to_string()),
                message: "feat(cli): update CLI module".to_string(),
                explanation: "Update CLI entry point".to_string(),
                files: vec!["crates/tsugi-cli/src/lib.rs".to_string()],
            }],
            unassigned_files: Vec::new(),
        };

        let db_path = tmp.path().join("ledger.sqlite");
        let vault = SafetyVault::open(&db_path).unwrap();
        let inference = Box::new(
            MockInferenceBackend::with_default_test_plan()
                .with_ready(true)
                .with_split_plan(partial_plan),
        );
        let engine = TsugiEngine::with_components(TsugiConfig::default(), vault, inference);

        let plan = engine
            .plan_split(tmp.path())
            .expect("plan_split should succeed");
        let committed: std::collections::HashSet<String> = plan
            .commits
            .iter()
            .flat_map(|c| c.files.iter().cloned())
            .collect();

        assert!(committed.contains("crates/tsugi-cli/src/lib.rs"));
        assert!(committed.contains("crates/tsugi-core/src/engine.rs"));
        assert!(committed.contains("grammars/tsugi_split.gbnf"));
        assert_eq!(plan.unassigned_files, vec!["debug.log".to_string()]);
    }

    fn spawn_coordinator_mock_http_server(
        responses: Vec<serde_json::Value>,
    ) -> (String, std::thread::JoinHandle<Vec<(String, serde_json::Value)>>) {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock listener");
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}");

        let handle = std::thread::spawn(move || {
            let mut captured = Vec::new();
            for resp_json in responses {
                let (mut stream, _) = listener.accept().expect("accept connection");
                let mut reader = BufReader::new(stream.try_clone().unwrap());

                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let path = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();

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
                }

                let mut body_bytes = vec![0u8; content_length];
                if content_length > 0 {
                    reader.read_exact(&mut body_bytes).unwrap();
                }
                let body: serde_json::Value =
                    serde_json::from_slice(&body_bytes).unwrap_or(serde_json::Value::Null);
                captured.push((path, body));

                let resp_body = resp_json.to_string();
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                stream.write_all(http_resp.as_bytes()).unwrap();
                stream.flush().unwrap();
            }
            captured
        });

        (url, handle)
    }

    #[test]
    fn test_plan_agentic_local_vs_escalated_inspect_truncation_and_step_caps() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        let big_payload = "A".repeat(4000);
        std::fs::write(tmp.path().join("big.txt"), &big_payload).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("big.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Initial big file", &tree, &[])
            .unwrap();

        // 1. Local1_5B route: caps max_agent_steps at 6 and truncates INSPECT output at 1200 chars
        let db1 = TempDir::new().unwrap();
        let vault1 = SafetyVault::open(&db1.path().join("ledger.sqlite")).unwrap();
        let mut local_steps = Vec::new();
        for _ in 0..8 {
            local_steps.push(AgentDecision::Inspect {
                thought: "Inspect big file".to_string(),
                cmds: vec!["git show HEAD:big.txt".to_string()],
            });
        }
        let local_cfg = TsugiConfig {
            max_agent_steps: 10, // Must still clamp to 6 on Local1_5B
            ..Default::default()
        };

        let engine_local = TsugiEngine::with_components(
            local_cfg,
            vault1,
            Box::new(MockInferenceBackend::with_default_test_plan().with_agent_sequence(local_steps)),
        );
        match engine_local
            .plan_agentic(tmp.path(), "inspect big file", &[])
            .expect("local agentic should succeed via fallback plan")
        {
            AgentPlanOutcome::Ready { observations, .. } => {
                assert_eq!(observations.len(), 6, "Local1_5B must clamp to <= 6 steps");
                assert_eq!(
                    observations[0].output.chars().count(),
                    1200,
                    "Local1_5B must truncate INSPECT output at 1200 chars"
                );
            }
            other => panic!("Expected Ready, got {other:?}"),
        }

        // 2. Escalated route: lifts step cap above 6 and preserves > 1200 chars of INSPECT output
        let db2 = TempDir::new().unwrap();
        let vault2 = SafetyVault::open(&db2.path().join("ledger.sqlite")).unwrap();
        let mut esc_steps = Vec::new();
        for _ in 0..8 {
            esc_steps.push(AgentDecision::Inspect {
                thought: "Inspect big file".to_string(),
                cmds: vec!["git show HEAD:big.txt".to_string()],
            });
        }
        esc_steps.push(AgentDecision::Plan(ResolutionPlan {
            root_cause: "Inspected full output".to_string(),
            risk_tier: RiskTier::ReadOnly,
            execution_steps: vec![crate::types::ExecutionStep {
                cmd: "git status".to_string(),
                explanation: "Check status".to_string(),
                requires_confirmation: false,
            }],
            rollback_cmd: "git status".to_string(),
            source: crate::types::PlanSource::LlmPrimary,
            confidence: 0.95,
        }));

        let esc_cfg = TsugiConfig {
            openai_api_base: Some("http://127.0.0.1:11434/v1".to_string()),
            escalated_max_agent_steps: 10,
            ..Default::default()
        };

        let engine_esc = TsugiEngine::with_components(
            esc_cfg,
            vault2,
            Box::new(MockInferenceBackend::with_default_test_plan().with_agent_sequence(esc_steps)),
        );
        match engine_esc
            .plan_agentic(tmp.path(), "inspect big file", &[])
            .expect("escalated agentic should succeed")
        {
            AgentPlanOutcome::Ready { observations, .. } => {
                assert_eq!(observations.len(), 8, "Escalated route must support > 6 steps");
                assert!(
                    observations[0].output.chars().count() >= 4000,
                    "Escalated route must preserve 4000-char INSPECT output, got {}",
                    observations[0].output.chars().count()
                );
            }
            other => panic!("Expected Ready, got {other:?}"),
        }
    }

    #[test]
    fn test_plan_agentic_escalated_conflict_via_mock_http_server() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        std::process::Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["config", "user.email", "test@test.com"])
            .current_dir(tmp.path())
            .output()
            .unwrap();

        let long_content = format!("// {}\nfn val() -> i32 {{ 1 }}\n", "X".repeat(3500));
        std::fs::write(tmp.path().join("conflict.rs"), &long_content).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("conflict.rs")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let base_tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@test.com").unwrap();
        let base_oid = repo
            .commit(Some("HEAD"), &sig, &sig, "Base", &base_tree, &[])
            .unwrap();
        let initial_branch = repo.head().unwrap().shorthand().unwrap().to_string();

        // Create divergent feature branch
        let base_commit = repo.find_commit(base_oid).unwrap();
        repo.branch("feature", &base_commit, false).unwrap();

        // Modify on initial branch
        std::fs::write(
            tmp.path().join("conflict.rs"),
            format!("// {}\nfn val() -> i32 {{ 2 }}\n", "X".repeat(3500)),
        )
        .unwrap();
        let mut idx_main = repo.index().unwrap();
        idx_main.add_path(Path::new("conflict.rs")).unwrap();
        idx_main.write().unwrap();
        let main_tree = repo.find_tree(idx_main.write_tree().unwrap()).unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Main edit", &main_tree, &[&base_commit])
            .unwrap();

        // Switch to feature and create conflicting edit
        std::process::Command::new("git")
            .args(["checkout", "feature"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        std::fs::write(
            tmp.path().join("conflict.rs"),
            format!("// {}\nfn val() -> i32 {{ 3 }}\n", "X".repeat(3500)),
        )
        .unwrap();
        let mut idx_feat = repo.index().unwrap();
        idx_feat.add_path(Path::new("conflict.rs")).unwrap();
        idx_feat.write().unwrap();
        let feat_tree = repo.find_tree(idx_feat.write_tree().unwrap()).unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Feat edit", &feat_tree, &[&base_commit])
            .unwrap();

        // Merge initial branch into feature to produce an active conflict
        let merge_out = std::process::Command::new("git")
            .args(["merge", &initial_branch])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        assert!(!merge_out.status.success(), "expected merge conflict");

        let inspect_resp = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_i1",
                        "type": "function",
                        "function": {
                            "name": "git_inspect",
                            "arguments": r#"{"thought":"Read full file from HEAD","cmds":["git show HEAD:conflict.rs"]}"#
                        }
                    }]
                }
            }]
        });
        let resolve_resp = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_r1",
                        "type": "function",
                        "function": {
                            "name": "resolve_conflict",
                            "arguments": r#"{"thought":"Delegate semantic conflict","files":["conflict.rs"]}"#
                        }
                    }]
                }
            }]
        });
        let (url, handle) = spawn_coordinator_mock_http_server(vec![inspect_resp, resolve_resp]);

        let db = TempDir::new().unwrap();
        let vault = SafetyVault::open(&db.path().join("ledger.sqlite")).unwrap();
        let cfg = TsugiConfig {
            merge_api_base: Some(format!("{url}/v1")),
            merge_model: Some("gpt-4o".to_string()),
            ..Default::default()
        };

        let engine = TsugiEngine::with_components(
            cfg,
            vault,
            Box::new(crate::engine::LlamaCliBackend),
        );
        let pre_state = engine.probe(tmp.path()).unwrap();
        assert!(
            !pre_state.conflicts.is_empty(),
            "expected active merge conflict before plan_agentic"
        );
        let outcome = engine
            .plan_agentic(tmp.path(), "resolve the conflict", &[])
            .expect("escalated conflict planning should succeed");

        match outcome {
            AgentPlanOutcome::ResolveConflicts {
                files,
                observations,
                ..
            } => {
                assert_eq!(files, vec!["conflict.rs".to_string()]);
                assert_eq!(observations.len(), 1);
                assert!(
                    observations[0].output.chars().count() > 3000,
                    "Expected > 3000 chars preserved from git_inspect, got {}",
                    observations[0].output.chars().count()
                );
            }
            other => panic!("Expected ResolveConflicts, got {other:?}"),
        }

        let reqs = handle.join().unwrap();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].0, "/v1/chat/completions");
        assert!(reqs[0].1["tools"].is_array());
        assert!(!reqs[0].1.to_string().contains("<|im_start|>"));
        // Turn 2 must include the full > 3000 char observation
        assert!(reqs[1].1.to_string().contains(&"X".repeat(3000)));
    }

    #[test]
    fn test_execute_with_recovery_routes_failed_verification_repair_to_merge_api_base() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        std::fs::write(tmp.path().join("a.txt"), "base\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("a.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Initial", &tree, &[])
            .unwrap();

        let inspect_resp = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_rec_i",
                        "type": "function",
                        "function": {
                            "name": "git_inspect",
                            "arguments": r#"{"thought":"Inspect repo","cmds":["git branch -a"]}"#
                        }
                    }]
                }
            }]
        });
        let plan_resp = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_rec_p",
                        "type": "function",
                        "function": {
                            "name": "propose_plan",
                            "arguments": r#"{"root_cause":"Missing branch","risk_tier":"READ_ONLY","execution_steps":[{"cmd":"git status","explanation":"Verify state"}],"rollback_cmd":"git status","confidence":0.92}"#
                        }
                    }]
                }
            }]
        });
        // 4 inspect turns (> hardcoded 3-step limit!) + 1 final plan turn
        let (url, handle) = spawn_coordinator_mock_http_server(vec![
            inspect_resp.clone(),
            inspect_resp.clone(),
            inspect_resp.clone(),
            inspect_resp,
            plan_resp,
        ]);

        let db = TempDir::new().unwrap();
        let vault = SafetyVault::open(&db.path().join("ledger.sqlite")).unwrap();
        let cfg = TsugiConfig {
            merge_api_base: Some(format!("{url}/v1")),
            merge_model: Some("gpt-4o".to_string()),
            escalated_max_agent_steps: 8,
            ..Default::default()
        };

        let engine = TsugiEngine::with_components(
            cfg,
            vault,
            Box::new(crate::engine::LlamaCliBackend),
        );
        let failing_plan = ResolutionPlan {
            root_cause: "Failing switch".to_string(),
            risk_tier: RiskTier::MutatingSafe,
            execution_steps: vec![crate::types::ExecutionStep {
                cmd: "git switch nonexistent-branch-xyz".to_string(),
                explanation: "Attempt branch switch".to_string(),
                requires_confirmation: false,
            }],
            rollback_cmd: "git status".to_string(),
            source: crate::types::PlanSource::Tier0,
            confidence: 1.0,
        };

        let observer = CapturingObserver::new(true);
        let outcome = engine
            .execute_with_recovery(tmp.path(), &failing_plan, "switch branch", &observer)
            .expect("recovery should succeed via merge_api_base");

        match outcome {
            RecoveryExecutionOutcome::Recovered {
                recovery_commands, ..
            } => {
                assert_eq!(recovery_commands, vec!["git status".to_string()]);
            }
            other => panic!("Expected Recovered outcome, got {other:?}"),
        }

        let reqs = handle.join().unwrap();
        assert_eq!(
            reqs.len(),
            5,
            "Escalated recovery must support > 3 iterations via merge_api_base"
        );
        assert_eq!(reqs[0].0, "/v1/chat/completions");
        assert!(reqs[0].1["tools"].is_array());
    }

    #[test]
    fn test_plan_agentic_and_recovery_read_only_tools_and_empty_guard() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        std::fs::create_dir_all(tmp.path().join("src")).unwrap();
        std::fs::write(
            tmp.path().join("src/lib.rs"),
            "pub fn compute_answer() -> i32 { 42 }\n",
        )
        .unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("src/lib.rs")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Add compute_answer", &tree, &[])
            .unwrap();

        // 1. plan_agentic executes ReadOnlyTools (read_file, search_code, git_show_commit, list_all_conflicts)
        let db1 = TempDir::new().unwrap();
        let vault1 = SafetyVault::open(&db1.path().join("ledger.sqlite")).unwrap();
        let final_plan = ResolutionPlan {
            root_cause: "Inspected codebase via read-only tools".to_string(),
            risk_tier: RiskTier::ReadOnly,
            execution_steps: vec![crate::types::ExecutionStep {
                cmd: "git status".to_string(),
                explanation: "Check status".to_string(),
                requires_confirmation: false,
            }],
            rollback_cmd: "git status".to_string(),
            source: crate::types::PlanSource::LlmPrimary,
            confidence: 0.95,
        };
        let inference1 = Box::new(
            MockInferenceBackend::with_default_test_plan().with_agent_sequence(vec![
                AgentDecision::ReadOnlyTools {
                    thought: "Inspect lib.rs, search compute_answer, show HEAD, list conflicts"
                        .to_string(),
                    calls: vec![
                        crate::types::ReadOnlyToolCall::ReadFile {
                            path: "src/lib.rs".to_string(),
                            start: Some(1),
                            end: Some(10),
                        },
                        crate::types::ReadOnlyToolCall::SearchCode {
                            query: "compute_answer".to_string(),
                            path: Some("src".to_string()),
                        },
                        crate::types::ReadOnlyToolCall::GitShowCommit {
                            sha: "HEAD".to_string(),
                            path: Some("src/lib.rs".to_string()),
                        },
                        crate::types::ReadOnlyToolCall::ListAllConflicts,
                    ],
                },
                AgentDecision::Plan(final_plan.clone()),
            ]),
        );
        let engine1 = TsugiEngine::with_components(TsugiConfig::default(), vault1, inference1);
        match engine1
            .plan_agentic(tmp.path(), "inspect lib.rs carefully", &[])
            .expect("ReadOnlyTools in plan_agentic should succeed")
        {
            AgentPlanOutcome::Ready { observations, .. } => {
                assert_eq!(observations.len(), 4);
                assert!(observations[0].cmd.contains("read_file(src/lib.rs"));
                assert!(observations[0].output.contains("compute_answer"));
                assert!(observations[1].cmd.contains("search_code(\"compute_answer\""));
                assert!(observations[1].output.contains("src/lib.rs:1:"));
                assert!(observations[2].cmd.contains("git_show_commit(HEAD"));
                assert!(observations[2].output.contains("Add compute_answer"));
                assert_eq!(observations[3].cmd, "list_all_conflicts()");
                assert!(observations[3].output.contains("TOTAL_CONFLICTS: 0"));
            }
            other => panic!("Expected Ready, got {other:?}"),
        }

        // 2. Empty ReadOnlyTools calls breaks immediately without wasting remaining step budget
        let db2 = TempDir::new().unwrap();
        let vault2 = SafetyVault::open(&db2.path().join("ledger.sqlite")).unwrap();
        let inference2 = Box::new(
            MockInferenceBackend::with_default_test_plan().with_agent_sequence(vec![
                AgentDecision::ReadOnlyTools {
                    thought: "Empty tool batch".to_string(),
                    calls: Vec::new(),
                },
                AgentDecision::ReadOnlyTools {
                    thought: "Should not be reached".to_string(),
                    calls: vec![crate::types::ReadOnlyToolCall::ListAllConflicts],
                },
            ]),
        );
        let engine2 = TsugiEngine::with_components(TsugiConfig::default(), vault2, inference2);
        match engine2
            .plan_agentic(tmp.path(), "empty read tools test", &[])
            .expect("empty calls should break cleanly to final plan")
        {
            AgentPlanOutcome::Ready { observations, .. } => {
                assert!(
                    observations.is_empty(),
                    "Empty calls must break before any subsequent loop step executes"
                );
            }
            other => panic!("Expected Ready, got {other:?}"),
        }

        // 3. execute_with_recovery handles ReadOnlyTools and empty-calls guard
        let db3 = TempDir::new().unwrap();
        let vault3 = SafetyVault::open(&db3.path().join("ledger.sqlite")).unwrap();
        let inference3 = Box::new(
            MockInferenceBackend::with_default_test_plan().with_agent_sequence(vec![
                AgentDecision::ReadOnlyTools {
                    thought: "Read file during recovery".to_string(),
                    calls: vec![crate::types::ReadOnlyToolCall::ReadFile {
                        path: "src/lib.rs".to_string(),
                        start: Some(1),
                        end: Some(5),
                    }],
                },
                AgentDecision::Plan(final_plan),
            ]),
        );
        let engine3 = TsugiEngine::with_components(TsugiConfig::default(), vault3, inference3);
        let failing_plan = ResolutionPlan {
            root_cause: "Failing switch".to_string(),
            risk_tier: RiskTier::MutatingSafe,
            execution_steps: vec![crate::types::ExecutionStep {
                cmd: "git switch nonexistent-branch-xyz".to_string(),
                explanation: "Attempt branch switch".to_string(),
                requires_confirmation: false,
            }],
            rollback_cmd: "git status".to_string(),
            source: crate::types::PlanSource::Tier0,
            confidence: 1.0,
        };
        let observer = CapturingObserver::new(true);
        match engine3
            .execute_with_recovery(tmp.path(), &failing_plan, "switch branch", &observer)
            .expect("recovery after ReadOnlyTools should succeed")
        {
            RecoveryExecutionOutcome::Recovered {
                recovery_commands, ..
            } => {
                assert_eq!(recovery_commands, vec!["git status".to_string()]);
            }
            other => panic!("Expected Recovered, got {other:?}"),
        }
    }

    #[test]
    fn test_plan_agentic_stronger_local_vs_default_1_5b_budgets() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        let big_payload = format!("{}\n", "L".repeat(9000));
        std::fs::write(tmp.path().join("large.txt"), &big_payload).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("large.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Add large file", &tree, &[])
            .unwrap();

        // 1. Default 1.5B (2048/4): clamps steps <= 6 and inspect_char_limit == 1200
        let db1 = TempDir::new().unwrap();
        let vault1 = SafetyVault::open(&db1.path().join("ledger.sqlite")).unwrap();
        let steps_default: Vec<AgentDecision> = (0..10)
            .map(|_| AgentDecision::ReadOnlyTools {
                thought: "Read large file".to_string(),
                calls: vec![crate::types::ReadOnlyToolCall::ReadFile {
                    path: "large.txt".to_string(),
                    start: Some(1),
                    end: Some(1),
                }],
            })
            .collect();
        let cfg_default = TsugiConfig {
            max_context_tokens: 2048,
            max_agent_steps: 10,
            ..Default::default()
        };
        let engine_default = TsugiEngine::with_components(
            cfg_default,
            vault1,
            Box::new(
                MockInferenceBackend::with_default_test_plan().with_agent_sequence(steps_default),
            ),
        );
        match engine_default
            .plan_agentic(tmp.path(), "inspect large file", &[])
            .expect("default 1.5B should succeed")
        {
            AgentPlanOutcome::Ready { observations, .. } => {
                assert_eq!(observations.len(), 6, "1.5B default clamps steps to 6");
                assert_eq!(
                    observations[0].output.chars().count(),
                    1200,
                    "1.5B default caps tool output at 1200 chars"
                );
            }
            other => panic!("Expected Ready, got {other:?}"),
        }

        // 2. Stronger local (16384 ctx): allows up to 12 steps and scales inspect_char_limit to 8192
        let db2 = TempDir::new().unwrap();
        let vault2 = SafetyVault::open(&db2.path().join("ledger.sqlite")).unwrap();
        let mut steps_strong: Vec<AgentDecision> = (0..9)
            .map(|_| AgentDecision::ReadOnlyTools {
                thought: "Read large file".to_string(),
                calls: vec![crate::types::ReadOnlyToolCall::ReadFile {
                    path: "large.txt".to_string(),
                    start: Some(1),
                    end: Some(1),
                }],
            })
            .collect();
        steps_strong.push(AgentDecision::Plan(ResolutionPlan {
            root_cause: "Inspected with stronger local budget".to_string(),
            risk_tier: RiskTier::ReadOnly,
            execution_steps: vec![crate::types::ExecutionStep {
                cmd: "git status".to_string(),
                explanation: "Check status".to_string(),
                requires_confirmation: false,
            }],
            rollback_cmd: "git status".to_string(),
            source: crate::types::PlanSource::LlmPrimary,
            confidence: 0.95,
        }));
        let cfg_strong = TsugiConfig {
            max_context_tokens: 16384,
            max_agent_steps: 10,
            ..Default::default()
        };
        let engine_strong = TsugiEngine::with_components(
            cfg_strong,
            vault2,
            Box::new(
                MockInferenceBackend::with_default_test_plan().with_agent_sequence(steps_strong),
            ),
        );
        match engine_strong
            .plan_agentic(tmp.path(), "inspect large file", &[])
            .expect("stronger local should succeed")
        {
            AgentPlanOutcome::Ready { observations, .. } => {
                assert_eq!(observations.len(), 9, "Stronger local allows > 6 steps");
                assert_eq!(
                    observations[0].output.chars().count(),
                    8192,
                    "Stronger local (16384) scales inspect_char_limit to 8192"
                );
            }
            other => panic!("Expected Ready, got {other:?}"),
        }
    }

    #[test]
    #[allow(deprecated)]
    fn test_execute_and_resolve_record_partial_commands_on_failure_and_abort() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        std::fs::write(tmp.path().join("f.txt"), "hello\n").unwrap();
        let mut idx = repo.index().unwrap();
        idx.add_path(Path::new("f.txt")).unwrap();
        idx.write().unwrap();
        let tree = repo.find_tree(idx.write_tree().unwrap()).unwrap();
        let sig = git2::Signature::now("Test", "test@test.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[]).unwrap();

        let vault = SafetyVault::open(&tmp.path().join("ledger.sqlite")).unwrap();
        let engine = TsugiEngine::with_components(
            TsugiConfig::default(),
            vault,
            Box::new(MockInferenceBackend::with_default_test_plan()),
        );

        let failing_plan = ResolutionPlan {
            root_cause: "Partial execution test".to_string(),
            risk_tier: RiskTier::ReadOnly,
            execution_steps: vec![
                ExecutionStep {
                    cmd: "git status".to_string(),
                    explanation: "First succeeds".to_string(),
                    requires_confirmation: false,
                },
                ExecutionStep {
                    cmd: "git non-existent-subcommand-xyz".to_string(),
                    explanation: "Second fails".to_string(),
                    requires_confirmation: false,
                },
            ],
            rollback_cmd: "none".to_string(),
            source: PlanSource::Tier0,
            confidence: 1.0,
        };
        let observer = crate::executor::CapturingObserver::new(true);
        assert!(engine.execute(tmp.path(), &failing_plan, "partial", &observer).is_err());

        let ops = engine.history(Some(&tmp.path().to_string_lossy()), 1).unwrap();
        assert!(!ops[0].success);
        assert!(
            ops[0].commands_executed.contains("git status"),
            "Expected partial executed command recorded on failure, got: {}",
            ops[0].commands_executed
        );

        // Verify resolve() records user-aborted execution in ledger too
        let abort_plan = ResolutionPlan {
            root_cause: "Abort audit test".to_string(),
            risk_tier: RiskTier::MutatingSafe,
            execution_steps: vec![
                ExecutionStep {
                    cmd: "git status".to_string(),
                    explanation: "Safe step".to_string(),
                    requires_confirmation: false,
                },
                ExecutionStep {
                    cmd: "git branch temp-abort".to_string(),
                    explanation: "Confirm step".to_string(),
                    requires_confirmation: true,
                },
            ],
            rollback_cmd: "none".to_string(),
            source: PlanSource::LlmPrimary,
            confidence: 0.9,
        };
        let vault2 = SafetyVault::open(&tmp.path().join("ledger2.sqlite")).unwrap();
        let engine2 = TsugiEngine::with_components(
            TsugiConfig::default(),
            vault2,
            Box::new(MockInferenceBackend::new(abort_plan)),
        );
        let abort_observer = crate::executor::CapturingObserver::new(false);
        let out = engine2.resolve(tmp.path(), "abort me", &abort_observer).unwrap();
        assert!(matches!(out, ResolutionOutcome::Aborted { .. }));
        let ops2 = engine2.history(Some(&tmp.path().to_string_lossy()), 1).unwrap();
        assert_eq!(ops2.len(), 1);
        assert!(!ops2[0].success);
        assert!(ops2[0].commands_executed.contains("git status"));
    }

    #[test]
    fn test_execute_split_notifies_observer_for_every_commit() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        std::fs::write(tmp.path().join("base.txt"), "base\n").unwrap();
        let mut idx = repo.index().unwrap();
        idx.add_path(Path::new("base.txt")).unwrap();
        idx.write().unwrap();
        let tree = repo.find_tree(idx.write_tree().unwrap()).unwrap();
        let sig = git2::Signature::now("Test", "test@test.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[]).unwrap();
        repo.config().unwrap().set_str("user.name", "Test").unwrap();
        repo.config().unwrap().set_str("user.email", "test@test.com").unwrap();

        std::fs::write(tmp.path().join("a.txt"), "a\n").unwrap();
        std::fs::write(tmp.path().join("b.txt"), "b\n").unwrap();

        let split_plan = SplitCommitPlan {
            summary: "Two files".to_string(),
            commits: vec![
                crate::types::ProposedCommit {
                    commit_type: "feat".to_string(),
                    scope: None,
                    message: "feat: add a".to_string(),
                    explanation: "Add a".to_string(),
                    files: vec!["a.txt".to_string()],
                },
                crate::types::ProposedCommit {
                    commit_type: "feat".to_string(),
                    scope: None,
                    message: "feat: add b".to_string(),
                    explanation: "Add b".to_string(),
                    files: vec!["b.txt".to_string()],
                },
            ],
            unassigned_files: Vec::new(),
        };

        let vault = SafetyVault::open(&tmp.path().join("ledger.sqlite")).unwrap();
        let engine = TsugiEngine::with_components(
            TsugiConfig::default(),
            vault,
            Box::new(MockInferenceBackend::with_default_test_plan()),
        );
        let observer = crate::executor::CapturingObserver::new(true);
        let committed = engine.execute_split(tmp.path(), &split_plan, &observer).unwrap();
        assert_eq!(committed.len(), 2);
        assert_eq!(observer.started_steps.lock().unwrap().len(), 2);
        assert_eq!(observer.completed_steps.lock().unwrap().len(), 2);
    }

    fn spawn_coordinator_edit_mock(
        responses: Vec<serde_json::Value>,
    ) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            for body_json in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                reader.read_line(&mut req_line).unwrap();
                let mut content_len = 0usize;
                loop {
                    let mut hdr = String::new();
                    reader.read_line(&mut hdr).unwrap();
                    if hdr == "\r\n" || hdr == "\n" || hdr.is_empty() {
                        break;
                    }
                    if let Some(v) = hdr.to_ascii_lowercase().strip_prefix("content-length:") {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
                if content_len > 0 {
                    let mut buf = vec![0u8; content_len];
                    reader.read_exact(&mut buf).unwrap();
                }
                let body = body_json.to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(resp.as_bytes()).unwrap();
                stream.flush().ok();
            }
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn test_permissioned_edit_session_preconditions_and_no_changes() {
        let tmp_unborn = TempDir::new().unwrap();
        git2::Repository::init(tmp_unborn.path()).unwrap();

        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        std::fs::write(tmp.path().join("src.txt"), "one\ntwo\nthree\n").unwrap();
        let mut idx = repo.index().unwrap();
        idx.add_path(Path::new("src.txt")).unwrap();
        idx.write().unwrap();
        let tree = repo.find_tree(idx.write_tree().unwrap()).unwrap();
        let sig = git2::Signature::now("Test", "test@test.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[]).unwrap();

        // 1. Disabled permission -> PolicyViolation
        let vault1 = SafetyVault::open(&tmp.path().join("l1.sqlite")).unwrap();
        let cfg1 = TsugiConfig {
            merge_api_base: Some("http://127.0.0.1:9999/v1".to_string()),
            ..Default::default()
        };
        let eng1 = TsugiEngine::with_components(
            cfg1,
            vault1,
            Box::new(MockInferenceBackend::with_default_test_plan()),
        );
        let err1 = eng1
            .run_permissioned_edit_session(tmp.path(), "edit", false, &[], |_| Ok(true))
            .unwrap_err();
        assert!(matches!(err1, TsugiError::PolicyViolation(_)));

        // 2. Local 1.5B only (no escalated endpoint) -> PolicyViolation
        let vault2 = SafetyVault::open(&tmp.path().join("l2.sqlite")).unwrap();
        let eng2 = TsugiEngine::with_components(
            TsugiConfig::default(),
            vault2,
            Box::new(MockInferenceBackend::with_default_test_plan()),
        );
        let err2 = eng2
            .run_permissioned_edit_session(tmp.path(), "edit", true, &[], |_| Ok(true))
            .unwrap_err();
        assert!(matches!(err2, TsugiError::PolicyViolation(_)));

        // 3. Unborn repo -> PolicyViolation
        let vault3 = SafetyVault::open(&tmp_unborn.path().join("l3.sqlite")).unwrap();
        let cfg3 = TsugiConfig {
            merge_api_base: Some("http://127.0.0.1:9999/v1".to_string()),
            ..Default::default()
        };
        let eng3 = TsugiEngine::with_components(
            cfg3,
            vault3,
            Box::new(MockInferenceBackend::with_default_test_plan()),
        );
        let err3 = eng3
            .run_permissioned_edit_session(tmp_unborn.path(), "edit", true, &[], |_| Ok(true))
            .unwrap_err();
        assert!(matches!(err3, TsugiError::PolicyViolation(_)));

        // 4. Plain-text 0-edit response -> NoChanges and no pending SafetyVault snapshot
        let (base_url, handle) = spawn_coordinator_edit_mock(vec![serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "No file changes are necessary."
                }
            }]
        })]);
        let vault4 = SafetyVault::open(&tmp.path().join("l4.sqlite")).unwrap();
        let cfg4 = TsugiConfig {
            merge_api_base: Some(base_url),
            allow_escalated_file_edits: true,
            ..Default::default()
        };
        let eng4 = TsugiEngine::with_components(
            cfg4,
            vault4,
            Box::new(MockInferenceBackend::with_default_test_plan()),
        );
        let out = eng4
            .run_permissioned_edit_session(tmp.path(), "check code", false, &[], |_| {
                panic!("confirm_fn should not be called when 0 files were modified");
            })
            .unwrap();
        assert_eq!(
            out,
            EditSessionOutcome::NoChanges {
                note: "No file changes are necessary.".to_string()
            }
        );
        assert!(eng4.latest_snapshot(tmp.path()).unwrap().is_none());
        handle.join().unwrap();

        // 5. Diff preview helper trims unchanged prefix/suffix cleanly
        let preview = build_edit_diff_preview(Some("a\nb\nc\n"), "a\nx\nc\n");
        assert_eq!(preview, vec!["- b".to_string(), "+ x".to_string()]);
    }
}
