//! # Multi-Protocol Inference Client & Hybrid Model Router
//!
//! Routes tasks between the local 1.5B model and configured escalated backends
//! (`OpenAiCompatible`, `Anthropic`, `Gemini`), with native tool-calling schemas
//! and plain-completion dispatch.

use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::debug;

use crate::config::{non_empty_trimmed, resolve_api_key};
use crate::engine::parse_agent_step_output;
use crate::formatter::build_user_prompt_with_limits;
use crate::inference_router::{
    build_http_client, default_model_for_protocol, redact_secret_text,
};
use crate::types::{
    AgentDecision, AgentObservation, BackendProtocol, ClarificationContext, EscalatedEndpoint,
    EscalationTaskKind, ExecutionStep, InferenceRoute, PlanSource, ReadOnlyToolCall, RepoState,
    ResolutionPlan, RiskTier, SessionTurn, TsugiConfig, TsugiError, resolve_inference_budgets,
};

const ESCALATED_AGENT_SYSTEM_PROMPT: &str = r#"You are tsugi, an autonomous enterprise Git agent. You receive [REPO_STATE], optional PREVIOUS_TURNS, optional OBSERVATIONS from previous read-only Git inspections, optional CLARIFICATION_QA, and USER_INTENT.
Select tool calls to take the next action:
- `read_file`: read a bounded line range (up to 400 lines / 32 KiB) from a repository-relative file when you need to inspect code, lockfiles, or config directly.
- `list_files`: list tracked and non-ignored untracked repository files (respecting `.gitignore`), optionally filtered by directory prefix and glob pattern (`*.rs`, `src/**/*.ts`).
- `search_code`: search tracked and non-ignored working-tree files for a literal substring or extended regex (`regex: true`, optional `case_insensitive: true`, capped at 50 matches).
- `git_show_commit`: inspect a single commit's metadata and diff (`git show`), optionally scoped to one repository-relative path.
- `list_all_conflicts`: list all active merge/rebase conflicts in the repository with conflict types, lockfile flags, and hunk summaries.
- `git_inspect`: run 1-3 strictly read-only git commands (e.g. `git log --oneline -n 10`, `git rev-list --left-right --count main...develop`, `git merge-base HEAD origin/main`, `git show :1:<file>`, `git reflog -n 10`) when you need more repository context before deciding.
- `resolve_conflict`: delegate active semantic code conflicts that require 3-way synthesis rather than blind `--ours`/`--theirs`.
- `ask_clarification` (when available): ask the developer a concise question ONLY when intent is genuinely ambiguous before rewriting shared history or discarding changes.
- `reply`: answer a read-only question or report when no Git changes are needed (for example, a branch is already up to date).
- `propose_plan`: emit the complete concrete Git resolution plan once ready to act.

Safety rules:
- Never claim uncommitted, staged, or untracked changes exist when `STAGED: +0 ~0 -0 R0 | UNSTAGED: ~0 -0 | UNTRACKED: 0`.
- Never use `git push --force` — always use `git push --force-with-lease`.
- Never use `git reset --hard` without a prior backup branch or stash.
- Stash uncommitted changes before destructive operations.
- Put a single git command per execution step (never use `;`, `|`, or newlines in `cmd`)."#;

pub const ESCALATED_EDIT_SYSTEM_PROMPT: &str = r#"You are tsugi, an enterprise-grade repository code-editing and verification assistant operating in permissioned edit/test mode.
You receive [REPO_STATE], optional REPO_RULES, optional PREVIOUS_TURNS, and the developer's USER_REQUEST.
Use the provided bounded tools to inspect and edit repository files cleanly:
- `read_file`: read a bounded line range (up to 400 lines / 32 KiB) from a repository-relative file
- `list_files`: list tracked and non-ignored repository files (respects `.gitignore`), with optional directory and glob pattern
- `search_code`: search repository files for a literal substring or extended regex (`regex: true`, `case_insensitive: true`)
- `git_show_commit`: inspect a single commit's metadata and diff
- `git_inspect`: run a strictly read-only git command (e.g. `git status`, `git diff`, `git log -n 5`)
- `patch_repo_file`: replace an exact unique substring within a repository-relative file
- `write_repo_file`: write complete content to a new or existing repository-relative file
- `finish_repair`: call once all requested edits are complete and repository verification should run

Rules:
1. Inspect existing files first when modifying code so edits match surrounding style, types, and tests.
2. Only edit repository-relative source/config/test files needed for the user's request; NEVER attempt to write `.git/`, paths outside the repository (`..`), or generated lockfiles.
3. NEVER emit `<<<<<<<`, `|||||||`, `=======`, or `>>>>>>>` conflict markers in any file.
4. If the request only asks a question or requires no file edits, respond directly in plain text with no write tool calls."#;

// ─────────────────────────────────────────────────────────────────────────────
// Public Tool & Response Types (used by M2 & M3)
// ─────────────────────────────────────────────────────────────────────────────

/// A single native tool invocation returned by an escalated model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallInvocation {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

/// One turn in a multi-turn native tool-calling conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolTurnMessage {
    User(String),
    Assistant {
        text: Option<String>,
        tool_calls: Vec<ToolCallInvocation>,
    },
    ToolResult {
        tool_call_id: String,
        tool_name: String,
        content: String,
        is_error: bool,
    },
}

/// Response from a multi-protocol tool-calling turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolTurnResponse {
    pub text: Option<String>,
    pub tool_calls: Vec<ToolCallInvocation>,
}

/// Typed repair/inspection tool action parsed from the Conflict Synthesis & Repair Tool Set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepairToolAction {
    ReadRepoFile {
        path: String,
        start_line: Option<usize>,
        end_line: Option<usize>,
    },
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
    GitInspect {
        cmd: String,
    },
    WriteRepoFile {
        path: String,
        content: String,
        rationale: String,
    },
    PatchRepoFile {
        path: String,
        search: String,
        replace: String,
        rationale: String,
    },
    FinishRepair {
        summary: String,
    },
}

/// Structured output returned by single-turn escalated merge synthesis.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct StructuredMergeResult {
    pub rationale: String,
    pub resolved_code: String,
    #[serde(default)]
    pub confidence: Option<f64>,
}

#[derive(Debug, Clone)]
struct ToolSpec {
    name: &'static str,
    description: &'static str,
    parameters: Value,
}

// ─────────────────────────────────────────────────────────────────────────────
// Protocol Inference & Hybrid Model Router
// ─────────────────────────────────────────────────────────────────────────────

/// Infer the wire protocol from `base_url` when no explicit protocol override is configured.
pub fn infer_protocol(base_url: &str, explicit: Option<BackendProtocol>) -> BackendProtocol {
    if let Some(proto) = explicit {
        return proto;
    }
    let lower = base_url.trim().to_ascii_lowercase();
    if lower.contains("anthropic.com") {
        BackendProtocol::Anthropic
    } else if lower.contains("generativelanguage.googleapis.com") {
        BackendProtocol::Gemini
    } else {
        BackendProtocol::OpenAiCompatible
    }
}

fn build_merge_endpoint(config: &TsugiConfig) -> Option<EscalatedEndpoint> {
    let base_url = non_empty_trimmed(config.merge_api_base.as_deref())?;
    let protocol = infer_protocol(&base_url, config.merge_protocol);
    let model = non_empty_trimmed(config.merge_model.as_deref())
        .unwrap_or_else(|| default_model_for_protocol(protocol).to_string());

    Some(EscalatedEndpoint {
        base_url,
        model,
        protocol,
        api_key_env: config.merge_api_key_env.clone(),
        inline_api_key: config.merge_api_key.clone(),
        context_tokens: config.escalated_context_tokens,
        generation_tokens: config.escalated_generation_tokens,
        max_agent_steps: config.escalated_max_agent_steps,
        source_is_merge_config: true,
    })
}

pub(crate) fn build_openai_endpoint_for_url(base_url: &str, config: &TsugiConfig) -> EscalatedEndpoint {
    let base = base_url.trim().to_string();
    let protocol = infer_protocol(&base, config.openai_protocol);
    let model = non_empty_trimmed(config.openai_model.as_deref())
        .unwrap_or_else(|| default_model_for_protocol(protocol).to_string());

    EscalatedEndpoint {
        base_url: base,
        model,
        protocol,
        api_key_env: config.openai_api_key_env.clone(),
        inline_api_key: None,
        context_tokens: config.escalated_context_tokens,
        generation_tokens: config.escalated_generation_tokens,
        max_agent_steps: config.escalated_max_agent_steps,
        source_is_merge_config: false,
    }
}

fn build_openai_endpoint(config: &TsugiConfig) -> Option<EscalatedEndpoint> {
    let base_url = non_empty_trimmed(config.openai_api_base.as_deref())?;
    Some(build_openai_endpoint_for_url(&base_url, config))
}

/// Select any configured escalated endpoint (`merge_api_base` preferred over `openai_api_base`),
/// independent of task-specific escalation flags.
pub fn select_escalation_endpoint(config: &TsugiConfig) -> Option<EscalatedEndpoint> {
    build_merge_endpoint(config).or_else(|| build_openai_endpoint(config))
}

/// Deterministic hybrid router selecting between `Local1_5B` and an `Escalated` endpoint.
pub fn select_inference_route(
    task: EscalationTaskKind,
    state: &RepoState,
    config: &TsugiConfig,
) -> InferenceRoute {
    let has_explicit_llama_server = non_empty_trimmed(config.llama_server_url.as_deref()).is_some();

    match task {
        EscalationTaskKind::SimpleGitOrDiagnose => InferenceRoute::Local1_5B,
        EscalationTaskKind::SplitOrExplain => {
            if !has_explicit_llama_server
                && let Some(ep) = build_openai_endpoint(config)
            {
                return InferenceRoute::Escalated(ep);
            }
            InferenceRoute::Local1_5B
        }
        EscalationTaskKind::AgentPlanning => {
            if state.conflicts.len() > 1 {
                if config.escalate_multi_file_merges
                    && let Some(ep) = select_escalation_endpoint(config)
                {
                    return InferenceRoute::Escalated(ep);
                }
            } else if !state.conflicts.is_empty()
                && config.escalate_semantic_conflicts
                && let Some(ep) = select_escalation_endpoint(config)
            {
                return InferenceRoute::Escalated(ep);
            }

            if !has_explicit_llama_server
                && let Some(ep) = build_openai_endpoint(config)
            {
                return InferenceRoute::Escalated(ep);
            }
            InferenceRoute::Local1_5B
        }
        EscalationTaskKind::SemanticConflict => {
            if config.escalate_semantic_conflicts
                && let Some(ep) = select_escalation_endpoint(config)
            {
                return InferenceRoute::Escalated(ep);
            }
            if !has_explicit_llama_server
                && let Some(ep) = build_openai_endpoint(config)
            {
                return InferenceRoute::Escalated(ep);
            }
            InferenceRoute::Local1_5B
        }
        EscalationTaskKind::MultiFileMerge => {
            if config.escalate_multi_file_merges
                && let Some(ep) = select_escalation_endpoint(config)
            {
                return InferenceRoute::Escalated(ep);
            }
            if state.conflicts.len() == 1
                && config.escalate_semantic_conflicts
                && let Some(ep) = select_escalation_endpoint(config)
            {
                return InferenceRoute::Escalated(ep);
            }
            if !has_explicit_llama_server
                && let Some(ep) = build_openai_endpoint(config)
            {
                return InferenceRoute::Escalated(ep);
            }
            InferenceRoute::Local1_5B
        }
        EscalationTaskKind::FailedVerificationRepair => {
            if config.escalate_failed_repairs
                && let Some(ep) = select_escalation_endpoint(config)
            {
                return InferenceRoute::Escalated(ep);
            }
            if !has_explicit_llama_server
                && let Some(ep) = build_openai_endpoint(config)
            {
                return InferenceRoute::Escalated(ep);
            }
            InferenceRoute::Local1_5B
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// HTTP Client & Multi-Protocol Wire Helpers
// ─────────────────────────────────────────────────────────────────────────────

fn escalated_http_client() -> Result<&'static reqwest::blocking::Client, TsugiError> {
    static CLIENT: OnceLock<Result<reqwest::blocking::Client, String>> = OnceLock::new();
    let res = CLIENT.get_or_init(|| {
        build_http_client(Duration::from_secs(5), Duration::from_secs(180))
            .map_err(|e| format!("Failed to initialize escalated HTTP client: {e}"))
    });
    match res {
        Ok(client) => Ok(client),
        Err(msg) => Err(TsugiError::InferenceError(msg.clone())),
    }
}

fn build_endpoint_url(endpoint: &EscalatedEndpoint) -> String {
    let base = endpoint.base_url.trim().trim_end_matches('/');
    match endpoint.protocol {
        BackendProtocol::OpenAiCompatible => {
            if base.ends_with("/chat/completions") {
                base.to_string()
            } else {
                format!("{base}/chat/completions")
            }
        }
        BackendProtocol::Anthropic => {
            if base.ends_with("/v1/messages") {
                base.to_string()
            } else if base.ends_with("/v1") {
                format!("{base}/messages")
            } else {
                format!("{base}/v1/messages")
            }
        }
        BackendProtocol::Gemini => {
            if base.contains(":generateContent") {
                base.to_string()
            } else if base.ends_with("/v1beta") || base.ends_with("/v1") {
                format!("{base}/models/{}:generateContent", endpoint.model)
            } else {
                format!("{base}/v1beta/models/{}:generateContent", endpoint.model)
            }
        }
    }
}

fn build_streaming_endpoint_url(endpoint: &EscalatedEndpoint) -> String {
    let url = build_endpoint_url(endpoint);
    if endpoint.protocol != BackendProtocol::Gemini {
        return url;
    }
    let rewritten = if url.contains(":streamGenerateContent") {
        url
    } else if url.contains(":generateContent") {
        url.replacen(":generateContent", ":streamGenerateContent", 1)
    } else {
        url
    };
    if rewritten.contains("alt=sse") {
        rewritten
    } else if rewritten.contains('?') {
        format!("{rewritten}&alt=sse")
    } else {
        format!("{rewritten}?alt=sse")
    }
}

fn apply_protocol_auth_headers(
    mut req: reqwest::blocking::RequestBuilder,
    protocol: BackendProtocol,
    api_key: Option<&str>,
) -> reqwest::blocking::RequestBuilder {
    match protocol {
        BackendProtocol::OpenAiCompatible => {
            if let Some(key) = api_key {
                req = req.header("Authorization", format!("Bearer {key}"));
            }
        }
        BackendProtocol::Anthropic => {
            req = req.header("anthropic-version", "2023-06-01");
            if let Some(key) = api_key {
                req = req.header("x-api-key", key);
            }
        }
        BackendProtocol::Gemini => {
            if let Some(key) = api_key {
                req = req.header("x-goog-api-key", key);
            }
        }
    }
    req
}

fn build_probe_url(endpoint: &EscalatedEndpoint) -> String {
    let base = endpoint.base_url.trim().trim_end_matches('/');
    match endpoint.protocol {
        BackendProtocol::OpenAiCompatible => {
            let root = base.strip_suffix("/chat/completions").unwrap_or(base);
            format!("{root}/models")
        }
        BackendProtocol::Anthropic => {
            let root = base
                .strip_suffix("/v1/messages")
                .or_else(|| base.strip_suffix("/v1"))
                .unwrap_or(base);
            format!("{root}/v1/models")
        }
        BackendProtocol::Gemini => {
            let root = base
                .split("/models/")
                .next()
                .unwrap_or(base)
                .trim_end_matches('/');
            let root = root
                .strip_suffix("/v1beta")
                .or_else(|| root.strip_suffix("/v1"))
                .unwrap_or(root);
            format!("{root}/v1beta/models?pageSize=20")
        }
    }
}

/// Result of probing an escalated backend endpoint without leaking secrets.
#[derive(Debug, Clone, Serialize)]
pub struct EndpointProbeResult {
    pub base_url: String,
    pub probe_url: String,
    pub protocol: BackendProtocol,
    pub model: String,
    pub reachable: bool,
    pub auth_configured: bool,
    pub model_listed: Option<bool>,
    pub status_code: Option<u16>,
    pub latency_ms: u128,
    pub detail: String,
}

fn check_model_in_list_json(body: &str, model: &str) -> Option<bool> {
    let parsed: Value = serde_json::from_str(body).ok()?;
    let target = model.trim();
    if let Some(items) = parsed.get("data").and_then(Value::as_array) {
        return Some(items.iter().any(|item| {
            item.get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| id == target)
        }));
    }
    if let Some(items) = parsed.get("models").and_then(Value::as_array) {
        return Some(items.iter().any(|item| {
            item.get("name")
                .and_then(Value::as_str)
                .is_some_and(|name| name == target || name == format!("models/{target}"))
        }));
    }
    None
}

/// Probe connectivity and authentication for the configured escalated endpoint.
pub fn probe_escalated_endpoint(config: &TsugiConfig) -> Result<EndpointProbeResult, TsugiError> {
    let endpoint = select_escalation_endpoint(config).ok_or_else(|| {
        TsugiError::ConfigError(
            "No escalation endpoint configured. Run `tsugi config set-escalation --preset ollama` (or openai/anthropic/gemini).".to_string(),
        )
    })?;
    let probe_url = build_probe_url(&endpoint);
    let api_key = resolve_api_key(config, &endpoint);
    let auth_configured = api_key.is_some();

    let client = build_http_client(Duration::from_secs(5), Duration::from_secs(10))?;

    let req = apply_protocol_auth_headers(client.get(&probe_url), endpoint.protocol, api_key.as_deref());
    let started = std::time::Instant::now();

    match req.send() {
        Ok(resp) => {
            let latency_ms = started.elapsed().as_millis();
            let status = resp.status();
            let code = status.as_u16();
            let body = resp.text().unwrap_or_default();
            if status.is_success() {
                let model_listed = check_model_in_list_json(&body, &endpoint.model);
                let detail = match model_listed {
                    Some(true) => format!("HTTP {code}; model '{}' listed by endpoint", endpoint.model),
                    Some(false) => format!(
                        "HTTP {code}; endpoint reachable, but model '{}' was not found in model list",
                        endpoint.model
                    ),
                    None => format!("HTTP {code}; endpoint reachable"),
                };
                Ok(EndpointProbeResult {
                    base_url: endpoint.base_url,
                    probe_url,
                    protocol: endpoint.protocol,
                    model: endpoint.model,
                    reachable: true,
                    auth_configured,
                    model_listed,
                    status_code: Some(code),
                    latency_ms,
                    detail,
                })
            } else {
                let snippet = redact_secret_text(&body, api_key.as_deref());
                let detail = if snippet.is_empty() {
                    format!("HTTP {code}")
                } else {
                    format!("HTTP {code}: {snippet}")
                };
                Ok(EndpointProbeResult {
                    base_url: endpoint.base_url,
                    probe_url,
                    protocol: endpoint.protocol,
                    model: endpoint.model,
                    reachable: false,
                    auth_configured,
                    model_listed: None,
                    status_code: Some(code),
                    latency_ms,
                    detail,
                })
            }
        }
        Err(err) => {
            let latency_ms = started.elapsed().as_millis();
            Ok(EndpointProbeResult {
                base_url: endpoint.base_url,
                probe_url,
                protocol: endpoint.protocol,
                model: endpoint.model,
                reachable: false,
                auth_configured,
                model_listed: None,
                status_code: None,
                latency_ms,
                detail: redact_secret_text(&err.to_string(), api_key.as_deref()),
            })
        }
    }
}

fn send_protocol_json(
    endpoint: &EscalatedEndpoint,
    payload: &Value,
    config: &TsugiConfig,
) -> Result<Value, TsugiError> {
    let client = escalated_http_client()?;
    let url = build_endpoint_url(endpoint);
    let api_key = resolve_api_key(config, endpoint);

    let req = apply_protocol_auth_headers(
        client
            .post(&url)
            .header("Content-Type", "application/json")
            .body(payload.to_string()),
        endpoint.protocol,
        api_key.as_deref(),
    );

    debug!("Sending {:?} request to {}", endpoint.protocol, url);

    let sanitized_url = redact_secret_text(&url, api_key.as_deref());
    let resp = req.send().map_err(|e| {
        TsugiError::InferenceError(format!(
            "HTTP request to {sanitized_url} failed: {}",
            redact_secret_text(&e.to_string(), api_key.as_deref())
        ))
    })?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().unwrap_or_default();
        return Err(TsugiError::InferenceError(format!(
            "Endpoint {sanitized_url} returned HTTP {status}: {}",
            redact_secret_text(&body, api_key.as_deref())
        )));
    }

    let text = resp.text().map_err(|e| {
        TsugiError::InferenceError(format!("Failed reading response body from {url}: {e}"))
    })?;

    serde_json::from_str::<Value>(&text).map_err(|e| {
        TsugiError::InferenceError(format!("Invalid JSON from endpoint {url}: {e}"))
    })
}

fn strip_additional_properties(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if k == "additionalProperties" {
                    continue;
                }
                out.insert(k.clone(), strip_additional_properties(v));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(strip_additional_properties).collect()),
        other => other.clone(),
    }
}

#[derive(Debug, Clone, Copy)]
enum ToolChoiceMode {
    Auto,
    Required,
}

fn build_tool_request_payload(
    endpoint: &EscalatedEndpoint,
    system_prompt: &str,
    conversation: &[ToolTurnMessage],
    tools: &[ToolSpec],
    tool_choice: ToolChoiceMode,
    max_tokens: usize,
) -> Value {
    match endpoint.protocol {
        BackendProtocol::OpenAiCompatible => {
            let mut messages = vec![json!({
                "role": "system",
                "content": system_prompt,
            })];
            for msg in conversation {
                match msg {
                    ToolTurnMessage::User(text) => {
                        messages.push(json!({
                            "role": "user",
                            "content": text,
                        }));
                    }
                    ToolTurnMessage::Assistant { text, tool_calls } => {
                        let mut obj = serde_json::Map::new();
                        obj.insert("role".to_string(), json!("assistant"));
                        match text {
                            Some(t) => {
                                obj.insert("content".to_string(), json!(t));
                            }
                            None => {
                                obj.insert("content".to_string(), Value::Null);
                            }
                        }
                        if !tool_calls.is_empty() {
                            let tc_json: Vec<Value> = tool_calls
                                .iter()
                                .map(|tc| {
                                    json!({
                                        "id": tc.id,
                                        "type": "function",
                                        "function": {
                                            "name": tc.name,
                                            "arguments": tc.arguments.to_string(),
                                        }
                                    })
                                })
                                .collect();
                            obj.insert("tool_calls".to_string(), Value::Array(tc_json));
                        }
                        messages.push(Value::Object(obj));
                    }
                    ToolTurnMessage::ToolResult {
                        tool_call_id,
                        content,
                        ..
                    } => {
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": tool_call_id,
                            "content": content,
                        }));
                    }
                }
            }

            let tools_json: Vec<Value> = tools
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.parameters,
                        }
                    })
                })
                .collect();

            let choice_str = match tool_choice {
                ToolChoiceMode::Auto => "auto",
                ToolChoiceMode::Required => "required",
            };

            json!({
                "model": endpoint.model,
                "temperature": 0.1,
                "max_tokens": max_tokens,
                "messages": messages,
                "tools": tools_json,
                "tool_choice": choice_str,
            })
        }
        BackendProtocol::Anthropic => {
            let mut messages: Vec<Value> = Vec::new();
            let mut pending_tool_results: Vec<Value> = Vec::new();

            let flush_tool_results = |pending: &mut Vec<Value>, out: &mut Vec<Value>| {
                if !pending.is_empty() {
                    out.push(json!({
                        "role": "user",
                        "content": std::mem::take(pending),
                    }));
                }
            };

            for msg in conversation {
                match msg {
                    ToolTurnMessage::User(text) => {
                        flush_tool_results(&mut pending_tool_results, &mut messages);
                        messages.push(json!({
                            "role": "user",
                            "content": text,
                        }));
                    }
                    ToolTurnMessage::Assistant { text, tool_calls } => {
                        flush_tool_results(&mut pending_tool_results, &mut messages);
                        let mut blocks: Vec<Value> = Vec::new();
                        if let Some(t) = text
                            && !t.is_empty()
                        {
                            blocks.push(json!({
                                "type": "text",
                                "text": t,
                            }));
                        }
                        for tc in tool_calls {
                            blocks.push(json!({
                                "type": "tool_use",
                                "id": tc.id,
                                "name": tc.name,
                                "input": tc.arguments,
                            }));
                        }
                        messages.push(json!({
                            "role": "assistant",
                            "content": blocks,
                        }));
                    }
                    ToolTurnMessage::ToolResult {
                        tool_call_id,
                        content,
                        is_error,
                        ..
                    } => {
                        pending_tool_results.push(json!({
                            "type": "tool_result",
                            "tool_use_id": tool_call_id,
                            "content": content,
                            "is_error": is_error,
                        }));
                    }
                }
            }
            flush_tool_results(&mut pending_tool_results, &mut messages);

            let tools_json: Vec<Value> = tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "input_schema": t.parameters,
                    })
                })
                .collect();

            let tool_choice_json = match tool_choice {
                ToolChoiceMode::Auto => json!({ "type": "auto" }),
                ToolChoiceMode::Required => json!({ "type": "any" }),
            };

            json!({
                "model": endpoint.model,
                "max_tokens": max_tokens,
                "temperature": 0.1,
                "system": system_prompt,
                "messages": messages,
                "tools": tools_json,
                "tool_choice": tool_choice_json,
            })
        }
        BackendProtocol::Gemini => {
            let mut contents: Vec<Value> = Vec::new();
            let mut pending_fn_responses: Vec<Value> = Vec::new();

            let flush_fn_responses = |pending: &mut Vec<Value>, out: &mut Vec<Value>| {
                if !pending.is_empty() {
                    out.push(json!({
                        "role": "user",
                        "parts": std::mem::take(pending),
                    }));
                }
            };

            for msg in conversation {
                match msg {
                    ToolTurnMessage::User(text) => {
                        flush_fn_responses(&mut pending_fn_responses, &mut contents);
                        contents.push(json!({
                            "role": "user",
                            "parts": [{ "text": text }],
                        }));
                    }
                    ToolTurnMessage::Assistant { text, tool_calls } => {
                        flush_fn_responses(&mut pending_fn_responses, &mut contents);
                        let mut parts: Vec<Value> = Vec::new();
                        if let Some(t) = text
                            && !t.is_empty()
                        {
                            parts.push(json!({ "text": t }));
                        }
                        for tc in tool_calls {
                            parts.push(json!({
                                "functionCall": {
                                    "name": tc.name,
                                    "args": tc.arguments,
                                }
                            }));
                        }
                        contents.push(json!({
                            "role": "model",
                            "parts": parts,
                        }));
                    }
                    ToolTurnMessage::ToolResult {
                        tool_name,
                        content,
                        is_error,
                        ..
                    } => {
                        pending_fn_responses.push(json!({
                            "functionResponse": {
                                "name": tool_name,
                                "response": {
                                    "result": content,
                                    "is_error": is_error,
                                }
                            }
                        }));
                    }
                }
            }
            flush_fn_responses(&mut pending_fn_responses, &mut contents);

            let declarations: Vec<Value> = tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "parameters": strip_additional_properties(&t.parameters),
                    })
                })
                .collect();

            let mode = match tool_choice {
                ToolChoiceMode::Auto => "AUTO",
                ToolChoiceMode::Required => "ANY",
            };

            json!({
                "systemInstruction": {
                    "parts": [{ "text": system_prompt }]
                },
                "contents": contents,
                "generationConfig": {
                    "temperature": 0.1,
                    "maxOutputTokens": max_tokens,
                },
                "tools": [{
                    "functionDeclarations": declarations,
                }],
                "toolConfig": {
                    "functionCallingConfig": {
                        "mode": mode,
                    }
                }
            })
        }
    }
}

fn parse_tool_turn_response(
    protocol: BackendProtocol,
    val: &Value,
) -> Result<ToolTurnResponse, TsugiError> {
    match protocol {
        BackendProtocol::OpenAiCompatible => {
            let msg = val
                .get("choices")
                .and_then(|c| c.get(0))
                .and_then(|c0| c0.get("message"))
                .ok_or_else(|| {
                    TsugiError::InferenceError(
                        "OpenAI response missing choices[0].message".to_string(),
                    )
                })?;

            let text = msg
                .get("content")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());

            let mut tool_calls = Vec::new();
            if let Some(arr) = msg.get("tool_calls").and_then(|v| v.as_array()) {
                for (idx, tc) in arr.iter().enumerate() {
                    let id = tc
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(ToString::to_string)
                        .unwrap_or_else(|| format!("call_{idx}"));
                    let func = tc.get("function").ok_or_else(|| {
                        TsugiError::InferenceError("OpenAI tool_call missing `function`".into())
                    })?;
                    let name = func
                        .get("name")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| {
                            TsugiError::InferenceError("OpenAI tool_call missing `name`".into())
                        })?
                        .to_string();
                    let raw_args = func.get("arguments").unwrap_or(&Value::Null);
                    let arguments = match raw_args {
                        Value::String(s) => {
                            let trimmed = s.trim();
                            if trimmed.is_empty() {
                                json!({})
                            } else {
                                match serde_json::from_str::<Value>(trimmed).map_err(|e| {
                                    TsugiError::InferenceError(format!(
                                        "Invalid JSON in tool_call arguments for `{name}`: {e}"
                                    ))
                                })? {
                                    Value::Null => json!({}),
                                    other => other,
                                }
                            }
                        }
                        other if other.is_object() => other.clone(),
                        Value::Null => json!({}),
                        other => other.clone(),
                    };
                    tool_calls.push(ToolCallInvocation {
                        id,
                        name,
                        arguments,
                    });
                }
            }

            Ok(ToolTurnResponse { text, tool_calls })
        }
        BackendProtocol::Anthropic => {
            let content = val
                .get("content")
                .and_then(|v| v.as_array())
                .ok_or_else(|| {
                    TsugiError::InferenceError("Anthropic response missing `content` array".into())
                })?;

            let mut text_parts = Vec::new();
            let mut tool_calls = Vec::new();

            for (idx, block) in content.iter().enumerate() {
                match block.get("type").and_then(|v| v.as_str()) {
                    Some("text") => {
                        if let Some(t) = block.get("text").and_then(|v| v.as_str())
                            && !t.trim().is_empty()
                        {
                            text_parts.push(t.trim().to_string());
                        }
                    }
                    Some("tool_use") => {
                        let id = block
                            .get("id")
                            .and_then(|v| v.as_str())
                            .map(ToString::to_string)
                            .unwrap_or_else(|| format!("toolu_{idx}"));
                        let name = block
                            .get("name")
                            .and_then(|v| v.as_str())
                            .ok_or_else(|| {
                                TsugiError::InferenceError(
                                    "Anthropic tool_use block missing `name`".into(),
                                )
                            })?
                            .to_string();
                        let arguments = block.get("input").cloned().unwrap_or_else(|| json!({}));
                        tool_calls.push(ToolCallInvocation {
                            id,
                            name,
                            arguments,
                        });
                    }
                    _ => {}
                }
            }

            let text = if text_parts.is_empty() {
                None
            } else {
                Some(text_parts.join("\n"))
            };
            Ok(ToolTurnResponse { text, tool_calls })
        }
        BackendProtocol::Gemini => {
            let parts = val
                .get("candidates")
                .and_then(|c| c.get(0))
                .and_then(|c0| c0.get("content"))
                .and_then(|c| c.get("parts"))
                .and_then(|p| p.as_array())
                .ok_or_else(|| {
                    TsugiError::InferenceError(
                        "Gemini response missing candidates[0].content.parts".into(),
                    )
                })?;

            let mut text_parts = Vec::new();
            let mut tool_calls = Vec::new();

            for (idx, part) in parts.iter().enumerate() {
                if let Some(t) = part.get("text").and_then(|v| v.as_str())
                    && !t.trim().is_empty()
                {
                    text_parts.push(t.trim().to_string());
                }
                if let Some(fc) = part.get("functionCall") {
                    let name = fc
                        .get("name")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| {
                            TsugiError::InferenceError(
                                "Gemini functionCall missing `name`".into(),
                            )
                        })?
                        .to_string();
                    let arguments = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                    tool_calls.push(ToolCallInvocation {
                        id: format!("gemini_call_{idx}"),
                        name,
                        arguments,
                    });
                }
            }

            let text = if text_parts.is_empty() {
                None
            } else {
                Some(text_parts.join("\n"))
            };
            Ok(ToolTurnResponse { text, tool_calls })
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Plain Completion Entry Points (All 3 Protocols: Buffered & SSE Streaming)
// ─────────────────────────────────────────────────────────────────────────────

fn build_plain_completion_payload(
    endpoint: &EscalatedEndpoint,
    system_prompt: &str,
    user_prompt: &str,
    max_tokens: usize,
    stream: bool,
) -> Value {
    match endpoint.protocol {
        BackendProtocol::OpenAiCompatible => {
            let mut obj = json!({
                "model": endpoint.model,
                "temperature": 0.1,
                "max_tokens": max_tokens,
                "messages": [
                    { "role": "system", "content": system_prompt },
                    { "role": "user", "content": user_prompt }
                ]
            });
            if stream && let Some(map) = obj.as_object_mut() {
                map.insert("stream".to_string(), json!(true));
            }
            obj
        }
        BackendProtocol::Anthropic => {
            let mut obj = json!({
                "model": endpoint.model,
                "max_tokens": max_tokens,
                "temperature": 0.1,
                "system": system_prompt,
                "messages": [
                    { "role": "user", "content": user_prompt }
                ]
            });
            if stream && let Some(map) = obj.as_object_mut() {
                map.insert("stream".to_string(), json!(true));
            }
            obj
        }
        BackendProtocol::Gemini => json!({
            "systemInstruction": {
                "parts": [{ "text": system_prompt }]
            },
            "contents": [
                {
                    "role": "user",
                    "parts": [{ "text": user_prompt }]
                }
            ],
            "generationConfig": {
                "temperature": 0.1,
                "maxOutputTokens": max_tokens
            }
        }),
    }
}

fn extract_plain_completion_text(
    protocol: BackendProtocol,
    val: &Value,
) -> Result<String, TsugiError> {
    match protocol {
        BackendProtocol::OpenAiCompatible => val["choices"][0]["message"]["content"]
            .as_str()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                TsugiError::InferenceError("Missing choices[0].message.content".into())
            }),
        BackendProtocol::Anthropic => {
            let content = val
                .get("content")
                .and_then(|v| v.as_array())
                .ok_or_else(|| {
                    TsugiError::InferenceError("Missing Anthropic content array".into())
                })?;
            let text: Vec<&str> = content
                .iter()
                .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
                .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                .collect();
            let joined = text.join("\n").trim().to_string();
            if joined.is_empty() {
                Err(TsugiError::InferenceError(
                    "Anthropic response contained no text blocks".into(),
                ))
            } else {
                Ok(joined)
            }
        }
        BackendProtocol::Gemini => {
            let parts = val
                .get("candidates")
                .and_then(|c| c.get(0))
                .and_then(|c0| c0.get("content"))
                .and_then(|c| c.get("parts"))
                .and_then(|p| p.as_array())
                .ok_or_else(|| {
                    TsugiError::InferenceError("Missing Gemini candidates[0].content.parts".into())
                })?;
            let text: Vec<&str> = parts
                .iter()
                .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                .collect();
            let joined = text.join("\n").trim().to_string();
            if joined.is_empty() {
                Err(TsugiError::InferenceError(
                    "Gemini response contained no text parts".into(),
                ))
            } else {
                Ok(joined)
            }
        }
    }
}

/// Execute a non-tool text/JSON completion across `OpenAiCompatible`, `Anthropic`, or `Gemini`.
pub fn query_plain_completion(
    endpoint: &EscalatedEndpoint,
    system_prompt: &str,
    user_prompt: &str,
    max_tokens: usize,
    config: &TsugiConfig,
) -> Result<String, TsugiError> {
    let payload = build_plain_completion_payload(endpoint, system_prompt, user_prompt, max_tokens, false);
    let val = send_protocol_json(endpoint, &payload, config)?;
    extract_plain_completion_text(endpoint.protocol, &val)
}

/// Execute a streaming non-tool text completion across `OpenAiCompatible`, `Anthropic`, or `Gemini`,
/// forwarding each parsed SSE delta chunk immediately to `on_delta` while falling back cleanly
/// when a proxy/server responds with non-streaming `application/json`.
pub fn query_plain_completion_streaming(
    endpoint: &EscalatedEndpoint,
    system_prompt: &str,
    user_prompt: &str,
    max_tokens: usize,
    config: &TsugiConfig,
    on_delta: &mut dyn FnMut(&str),
) -> Result<String, TsugiError> {
    use std::io::BufRead;

    let client = escalated_http_client()?;
    let url = build_streaming_endpoint_url(endpoint);
    let api_key = resolve_api_key(config, endpoint);
    let payload = build_plain_completion_payload(endpoint, system_prompt, user_prompt, max_tokens, true);

    let req = apply_protocol_auth_headers(
        client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream, application/json")
            .body(payload.to_string()),
        endpoint.protocol,
        api_key.as_deref(),
    );

    debug!("Sending streaming {:?} request to {}", endpoint.protocol, url);

    let sanitized_url = redact_secret_text(&url, api_key.as_deref());
    let resp = req.send().map_err(|e| {
        TsugiError::InferenceError(format!(
            "Streaming HTTP request to {sanitized_url} failed: {}",
            redact_secret_text(&e.to_string(), api_key.as_deref())
        ))
    })?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().unwrap_or_default();
        return Err(TsugiError::InferenceError(format!(
            "Endpoint {sanitized_url} returned HTTP {status}: {}",
            redact_secret_text(&body, api_key.as_deref())
        )));
    }

    let is_json_ct = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("application/json"));

    let emit_json_fallback = |raw_json: &str, on_delta: &mut dyn FnMut(&str)| -> Result<String, TsugiError> {
        let val = serde_json::from_str::<Value>(raw_json).map_err(|e| {
            TsugiError::InferenceError(format!("Invalid JSON from endpoint {sanitized_url}: {e}"))
        })?;
        if let Some(err) = val.get("error").filter(|e| !e.is_null()) {
            return Err(TsugiError::InferenceError(format!(
                "Endpoint {sanitized_url} returned error: {}",
                redact_secret_text(&err.to_string(), api_key.as_deref())
            )));
        }
        let full = extract_plain_completion_text(endpoint.protocol, &val)?;
        on_delta(&full);
        Ok(full)
    };

    if is_json_ct {
        let text = resp.text().map_err(|e| {
            TsugiError::InferenceError(format!(
                "Failed reading response body from {sanitized_url}: {}",
                redact_secret_text(&e.to_string(), api_key.as_deref())
            ))
        })?;
        return emit_json_fallback(&text, on_delta);
    }

    let mut reader = std::io::BufReader::new(resp);
    let mut accumulated = String::new();
    let mut saw_sse = false;
    let mut current_event: Option<String> = None;
    let mut line = String::new();

    loop {
        line.clear();
        let read_bytes = reader.read_line(&mut line).map_err(|e| {
            TsugiError::InferenceError(format!(
                "Failed reading SSE stream from {sanitized_url}: {}",
                redact_secret_text(&e.to_string(), api_key.as_deref())
            ))
        })?;
        if read_bytes == 0 {
            break;
        }

        let trimmed = line.trim();
        if trimmed.is_empty() {
            current_event = None;
            continue;
        }

        if !saw_sse && trimmed.starts_with('{') {
            let mut raw_json = trimmed.to_string();
            std::io::Read::read_to_string(&mut reader, &mut raw_json).map_err(|e| {
                TsugiError::InferenceError(format!(
                    "Failed reading JSON fallback body from {sanitized_url}: {}",
                    redact_secret_text(&e.to_string(), api_key.as_deref())
                ))
            })?;
            return emit_json_fallback(&raw_json, on_delta);
        }

        if let Some(evt) = trimmed.strip_prefix("event:") {
            saw_sse = true;
            current_event = Some(evt.trim().to_string());
            continue;
        }

        let Some(raw_payload) = trimmed.strip_prefix("data:") else {
            continue;
        };
        saw_sse = true;
        let payload = raw_payload.trim();
        if payload.is_empty() {
            continue;
        }
        if payload == "[DONE]" {
            break;
        }

        let Ok(val) = serde_json::from_str::<Value>(payload) else {
            continue;
        };

        match endpoint.protocol {
            BackendProtocol::OpenAiCompatible => {
                if let Some(err) = val.get("error").filter(|e| !e.is_null()) {
                    return Err(TsugiError::InferenceError(format!(
                        "Streaming error from {sanitized_url}: {}",
                        redact_secret_text(&err.to_string(), api_key.as_deref())
                    )));
                }
                if let Some(chunk) = val
                    .get("choices")
                    .and_then(|c| c.get(0))
                    .and_then(|c0| c0.get("delta"))
                    .and_then(|d| d.get("content"))
                    .and_then(|s| s.as_str())
                    && !chunk.is_empty()
                {
                    accumulated.push_str(chunk);
                    on_delta(chunk);
                }
            }
            BackendProtocol::Anthropic => {
                let evt_type = val
                    .get("type")
                    .and_then(|t| t.as_str())
                    .or(current_event.as_deref());
                if evt_type == Some("error") || val.get("error").is_some_and(|e| !e.is_null()) {
                    return Err(TsugiError::InferenceError(format!(
                        "Anthropic streaming error from {sanitized_url}: {}",
                        redact_secret_text(&val.to_string(), api_key.as_deref())
                    )));
                }
                if evt_type == Some("content_block_delta")
                    && let Some(delta) = val.get("delta")
                    && delta.get("type").and_then(|t| t.as_str()) == Some("text_delta")
                    && let Some(chunk) = delta.get("text").and_then(|t| t.as_str())
                    && !chunk.is_empty()
                {
                    accumulated.push_str(chunk);
                    on_delta(chunk);
                }
                if evt_type == Some("message_stop") {
                    break;
                }
            }
            BackendProtocol::Gemini => {
                if let Some(err) = val.get("error").filter(|e| !e.is_null()) {
                    return Err(TsugiError::InferenceError(format!(
                        "Gemini streaming error from {sanitized_url}: {}",
                        redact_secret_text(&err.to_string(), api_key.as_deref())
                    )));
                }
                if let Some(parts) = val
                    .get("candidates")
                    .and_then(|c| c.get(0))
                    .and_then(|c0| c0.get("content"))
                    .and_then(|c| c.get("parts"))
                    .and_then(|p| p.as_array())
                {
                    for part in parts {
                        if let Some(chunk) = part.get("text").and_then(|t| t.as_str())
                            && !chunk.is_empty()
                        {
                            accumulated.push_str(chunk);
                            on_delta(chunk);
                        }
                    }
                }
            }
        }
    }

    let trimmed = accumulated.trim().to_string();
    if trimmed.is_empty() {
        Err(TsugiError::InferenceError(format!(
            "Streaming completion from {sanitized_url} returned empty text"
        )))
    } else {
        Ok(trimmed)
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Agentic Planning Tool Set (Native Tool-Calling + JSON Content Fallback)
// ─────────────────────────────────────────────────────────────────────────────

fn read_only_tool_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "read_file",
            description: "Read a bounded line range from a repository-relative file (up to 400 lines / 32 KiB per call).",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Repository-relative file path" },
                    "start": { "type": "integer", "description": "Optional 1-based inclusive start line (default 1)" },
                    "end": { "type": "integer", "description": "Optional 1-based inclusive end line (clamped to start + 399)" }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "search_code",
            description: "Search repository files for a literal substring or extended regex (respecting .gitignore when regex or case_insensitive is true; capped at 50 matches).",
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Non-empty literal substring or extended regex to search for (1..=256 chars)" },
                    "path": { "type": "string", "description": "Optional repository-relative file or directory prefix to scope search" },
                    "regex": { "type": "boolean", "description": "If true, treat query as an extended regular expression via .gitignore-aware git grep" },
                    "case_insensitive": { "type": "boolean", "description": "If true, match case-insensitively via .gitignore-aware git grep" }
                },
                "required": ["query"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "list_files",
            description: "List tracked and non-ignored untracked repository files (respects .gitignore), optionally scoped to a directory and filtered by a glob pattern (e.g. '*.rs', 'src/**/*.ts').",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Optional repository-relative directory prefix" },
                    "pattern": { "type": "string", "description": "Optional glob pattern ('*', '?', '**')" }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "git_show_commit",
            description: "Inspect a single commit's metadata and diff (`git show`), optionally scoped to one repository-relative path.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "sha": { "type": "string", "description": "Commit SHA or safe single-commit ref (e.g. HEAD, HEAD~1, abc1234, MERGE_HEAD)" },
                    "path": { "type": "string", "description": "Optional repository-relative path to filter the commit diff" }
                },
                "required": ["sha"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "list_all_conflicts",
            description: "List all active merge/rebase conflicts in the repository with conflict types, lockfile flags, and hunk summaries.",
            parameters: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
    ]
}

fn is_read_only_tool_name(name: &str) -> bool {
    matches!(
        name,
        "read_file" | "search_code" | "list_files" | "git_show_commit" | "list_all_conflicts"
    )
}

fn is_recognized_planning_tool(name: &str) -> bool {
    is_read_only_tool_name(name)
        || matches!(
            name,
            "git_inspect" | "resolve_conflict" | "ask_clarification" | "reply" | "propose_plan"
        )
}

fn parse_optional_usize(val: Option<&Value>) -> Option<usize> {
    val.and_then(|v| v.as_u64())
        .and_then(|n| usize::try_from(n).ok())
}

fn parse_optional_non_empty_string(val: Option<&Value>) -> Option<String> {
    val.and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn tool_call_to_read_only_tool(call: &ToolCallInvocation) -> Result<ReadOnlyToolCall, TsugiError> {
    let args = &call.arguments;
    match call.name.as_str() {
        "read_file" => {
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| TsugiError::InferenceError("`read_file` missing `path`".into()))?
                .to_string();
            let start = parse_optional_usize(args.get("start"));
            let end = parse_optional_usize(args.get("end"));
            Ok(ReadOnlyToolCall::ReadFile { path, start, end })
        }
        "search_code" => {
            let query = args
                .get("query")
                .and_then(|v| v.as_str())
                .ok_or_else(|| TsugiError::InferenceError("`search_code` missing `query`".into()))?
                .to_string();
            let path = parse_optional_non_empty_string(args.get("path"));
            let is_regex = args.get("regex").and_then(|v| v.as_bool()).unwrap_or(false);
            let case_insensitive = args
                .get("case_insensitive")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if is_regex || case_insensitive {
                Ok(ReadOnlyToolCall::SearchRegex {
                    query,
                    path,
                    case_insensitive,
                })
            } else {
                Ok(ReadOnlyToolCall::SearchCode { query, path })
            }
        }
        "list_files" => {
            let path = parse_optional_non_empty_string(args.get("path"));
            let pattern = parse_optional_non_empty_string(args.get("pattern"));
            Ok(ReadOnlyToolCall::ListFiles { path, pattern })
        }
        "git_show_commit" => {
            let sha = args
                .get("sha")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    TsugiError::InferenceError("`git_show_commit` missing `sha`".into())
                })?
                .to_string();
            let path = parse_optional_non_empty_string(args.get("path"));
            Ok(ReadOnlyToolCall::GitShowCommit { sha, path })
        }
        "list_all_conflicts" => Ok(ReadOnlyToolCall::ListAllConflicts),
        other => Err(TsugiError::InferenceError(format!(
            "Unknown read-only tool `{other}`"
        ))),
    }
}

fn agent_planning_tools(allow_clarification: bool) -> Vec<ToolSpec> {
    let mut tools = vec![
        ToolSpec {
            name: "git_inspect",
            description: "Run 1-3 strictly read-only git inspection commands to gather additional repository context.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "thought": { "type": "string", "description": "Why inspection is needed" },
                    "cmds": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1,
                        "maxItems": 3
                    }
                },
                "required": ["cmds"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "resolve_conflict",
            description: "Delegate active semantic code conflicts to 3-way merge synthesis.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "thought": { "type": "string" },
                    "files": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1
                    }
                },
                "required": ["thought", "files"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "reply",
            description: "Reply directly with a factual answer or no-op report when no Git mutations are needed.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "thought": { "type": "string" },
                    "reply": { "type": "string" }
                },
                "required": ["thought", "reply"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "propose_plan",
            description: "Emit a concrete, guardrail-compliant Git resolution plan.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "root_cause": { "type": "string" },
                    "risk_tier": {
                        "type": "string",
                        "enum": ["READ_ONLY", "MUTATING_SAFE", "MUTATING_DANGEROUS", "HISTORY_REWRITE"]
                    },
                    "execution_steps": {
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "type": "object",
                            "properties": {
                                "cmd": { "type": "string" },
                                "explanation": { "type": "string" },
                                "requires_confirmation": { "type": "boolean" }
                            },
                            "required": ["cmd", "explanation"],
                            "additionalProperties": false
                        }
                    },
                    "rollback_cmd": { "type": "string" },
                    "confidence": { "type": "number" }
                },
                "required": ["root_cause", "risk_tier", "execution_steps", "rollback_cmd"],
                "additionalProperties": false
            }),
        },
    ];

    if allow_clarification {
        tools.insert(
            2,
            ToolSpec {
                name: "ask_clarification",
                description: "Ask the developer a clarifying question before making an ambiguous destructive or history-rewriting change.",
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "thought": { "type": "string" },
                        "question": { "type": "string" }
                    },
                    "required": ["thought", "question"],
                    "additionalProperties": false
                }),
            },
        );
    }

    tools.extend(read_only_tool_specs());
    tools
}

/// Execute one agentic planning step against an escalated backend using native tool-calling,
/// with dynamic budgets via [`resolve_inference_budgets`] and clean text tool-call / JSON content
/// fallback when an OpenAI-compatible server omits `tool_calls`.
#[allow(clippy::too_many_arguments)]
pub fn query_agent_step_native(
    endpoint: &EscalatedEndpoint,
    state: &RepoState,
    user_intent: &str,
    observations: &[AgentObservation],
    session_history: &[SessionTurn],
    clarification: Option<&ClarificationContext>,
    allow_clarification: bool,
    config: &TsugiConfig,
) -> Result<AgentDecision, TsugiError> {
    let budgets = resolve_inference_budgets(&InferenceRoute::Escalated(endpoint.clone()), config);
    let fact_sheet = state.to_fact_sheet_expanded(budgets.fact_sheet_char_limit);
    let base_prompt = build_user_prompt_with_limits(
        &fact_sheet,
        user_intent,
        observations,
        session_history,
        clarification,
        budgets.history_limit,
        budgets.observation_limit,
    );
    let rules_section = crate::read_tools::format_repo_rules_section(&state.repo_root, 4_000);
    let user_prompt = if rules_section.is_empty() {
        base_prompt
    } else {
        format!("{rules_section}{base_prompt}")
    };
    let tools = agent_planning_tools(allow_clarification);
    let conversation = [ToolTurnMessage::User(user_prompt)];
    let payload = build_tool_request_payload(
        endpoint,
        ESCALATED_AGENT_SYSTEM_PROMPT,
        &conversation,
        &tools,
        ToolChoiceMode::Required,
        budgets.plan_generation_tokens,
    );

    let val = send_protocol_json(endpoint, &payload, config)?;
    let parsed = parse_tool_turn_response(endpoint.protocol, &val)?;

    if !parsed.tool_calls.is_empty() {
        let mut ro_calls = Vec::new();
        for tc in &parsed.tool_calls {
            if is_read_only_tool_name(&tc.name) {
                ro_calls.push(tool_call_to_read_only_tool(tc)?);
                if ro_calls.len() >= 5 {
                    break;
                }
            }
        }
        if !ro_calls.is_empty() {
            let thought = parsed
                .text
                .clone()
                .unwrap_or_else(|| format!("Inspect codebase ({} tool call(s))", ro_calls.len()));
            return Ok(AgentDecision::ReadOnlyTools {
                thought,
                calls: ro_calls,
            });
        }
        if let Some(call) = parsed.tool_calls.first() {
            return tool_call_to_agent_decision(call);
        }
    }

    if let Some(ref text) = parsed.text {
        if let Some(fallback_call) = try_parse_text_tool_call(text)
            && is_recognized_planning_tool(&fallback_call.name)
        {
            if is_read_only_tool_name(&fallback_call.name) {
                let ro_call = tool_call_to_read_only_tool(&fallback_call)?;
                return Ok(AgentDecision::ReadOnlyTools {
                    thought: format!("Inspect codebase ({})", ro_call.display_label()),
                    calls: vec![ro_call],
                });
            }
            return tool_call_to_agent_decision(&fallback_call);
        }
        return parse_agent_step_output(text);
    }

    Err(TsugiError::InferenceError(
        "Escalated agent step returned neither tool_calls nor text content".into(),
    ))
}

#[derive(Debug, Deserialize)]
struct ProposePlanArgs {
    root_cause: String,
    risk_tier: String,
    execution_steps: Vec<ProposeStepArgs>,
    rollback_cmd: String,
    #[serde(default)]
    confidence: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct ProposeStepArgs {
    cmd: String,
    explanation: String,
    #[serde(default)]
    requires_confirmation: Option<bool>,
}

fn tool_call_to_agent_decision(call: &ToolCallInvocation) -> Result<AgentDecision, TsugiError> {
    let args = &call.arguments;
    match call.name.as_str() {
        "git_inspect" => {
            let thought = args
                .get("thought")
                .and_then(|v| v.as_str())
                .unwrap_or("Inspect repository state")
                .to_string();
            let cmds: Vec<String> = args
                .get("cmds")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_default();
            if cmds.is_empty() {
                return Err(TsugiError::InferenceError(
                    "Tool `git_inspect` returned empty `cmds`".into(),
                ));
            }
            Ok(AgentDecision::Inspect { thought, cmds })
        }
        "resolve_conflict" => {
            let thought = args
                .get("thought")
                .and_then(|v| v.as_str())
                .unwrap_or("Resolve semantic conflicts")
                .to_string();
            let files: Vec<String> = args
                .get("files")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_default();
            Ok(AgentDecision::ResolveConflict { thought, files })
        }
        "ask_clarification" => {
            let thought = args
                .get("thought")
                .and_then(|v| v.as_str())
                .unwrap_or("Need clarification")
                .to_string();
            let question = args
                .get("question")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("Please clarify how you want to proceed.")
                .to_string();
            Ok(AgentDecision::AskClarification { thought, question })
        }
        "reply" => {
            let thought = args
                .get("thought")
                .and_then(|v| v.as_str())
                .unwrap_or("Direct response")
                .to_string();
            let reply = args
                .get("reply")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| thought.clone());
            Ok(AgentDecision::Reply { thought, reply })
        }
        "propose_plan" => {
            let parsed: ProposePlanArgs = serde_json::from_value(args.clone()).map_err(|e| {
                TsugiError::InferenceError(format!("Invalid `propose_plan` arguments: {e}"))
            })?;
            let risk_tier = match parsed.risk_tier.to_uppercase().as_str() {
                "READ_ONLY" => RiskTier::ReadOnly,
                "MUTATING_SAFE" => RiskTier::MutatingSafe,
                "MUTATING_DANGEROUS" => RiskTier::MutatingDangerous,
                "HISTORY_REWRITE" => RiskTier::HistoryRewrite,
                _ => RiskTier::MutatingDangerous,
            };
            let execution_steps = parsed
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
            Ok(AgentDecision::Plan(ResolutionPlan {
                root_cause: parsed.root_cause,
                risk_tier,
                execution_steps,
                rollback_cmd: parsed.rollback_cmd,
                source: PlanSource::LlmPrimary,
                confidence: parsed.confidence.unwrap_or(0.9),
            }))
        }
        other => Err(TsugiError::InferenceError(format!(
            "Unknown planning tool call `{other}`"
        ))),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Conflict Synthesis & Repair Tool Set (Multi-Turn Tool Loop + Single-Turn Synthesis)
// ─────────────────────────────────────────────────────────────────────────────

fn repair_tool_specs() -> Vec<ToolSpec> {
    let mut specs = read_only_tool_specs();
    specs.extend(vec![
        ToolSpec {
            name: "git_inspect",
            description: "Execute a strictly read-only git inspection command.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "cmd": { "type": "string", "description": "Read-only git command (e.g. git status, git diff)" }
                },
                "required": ["cmd"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "write_repo_file",
            description: "Write complete conflict-marker-free content to a repository-relative file.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" },
                    "rationale": { "type": "string" }
                },
                "required": ["path", "content", "rationale"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "patch_repo_file",
            description: "Replace an exact unique substring within a repository-relative file.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "search": { "type": "string" },
                    "replace": { "type": "string" },
                    "rationale": { "type": "string" }
                },
                "required": ["path", "search", "replace", "rationale"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "finish_repair",
            description: "Signal that edits for this repair iteration are complete and verification should re-run.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "summary": { "type": "string" }
                },
                "required": ["summary"],
                "additionalProperties": false
            }),
        },
    ]);
    specs
}

fn single_turn_merge_tools() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "submit_merge_resolution",
        description: "Submit the resolved conflict-free code/file content and rationale.",
        parameters: json!({
            "type": "object",
            "properties": {
                "rationale": { "type": "string" },
                "resolved_code": { "type": "string" },
                "confidence": { "type": "number" }
            },
            "required": ["rationale", "resolved_code"],
            "additionalProperties": false
        }),
    }]
}

/// Execute one turn of the Conflict Synthesis & Repair Tool Set (`read_repo_file`, `git_inspect`,
/// `write_repo_file`, `patch_repo_file`, `finish_repair`) across any `BackendProtocol`.
pub fn query_merge_or_repair_tools(
    endpoint: &EscalatedEndpoint,
    system_prompt: &str,
    conversation: &[ToolTurnMessage],
    max_tokens: usize,
    config: &TsugiConfig,
) -> Result<ToolTurnResponse, TsugiError> {
    let tools = repair_tool_specs();
    let payload = build_tool_request_payload(
        endpoint,
        system_prompt,
        conversation,
        &tools,
        ToolChoiceMode::Auto,
        max_tokens,
    );

    let val = send_protocol_json(endpoint, &payload, config)?;
    let mut resp = parse_tool_turn_response(endpoint.protocol, &val)?;

    // Fallback for OpenAI-compatible servers that return a JSON tool call in message.content
    if resp.tool_calls.is_empty()
        && let Some(ref text) = resp.text
        && let Some(fallback_call) = try_parse_text_tool_call(text)
    {
        resp.tool_calls.push(fallback_call);
    }

    Ok(resp)
}

fn try_parse_text_tool_call(raw: &str) -> Option<ToolCallInvocation> {
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    if end < start {
        return None;
    }
    let val = serde_json::from_str::<Value>(&raw[start..=end]).ok()?;
    let name = val
        .get("name")
        .or_else(|| val.get("tool"))
        .and_then(|v| v.as_str())?;
    let arguments = val
        .get("arguments")
        .or_else(|| val.get("input"))
        .or_else(|| val.get("args"))
        .cloned()
        .unwrap_or_else(|| json!({}));

    Some(ToolCallInvocation {
        id: "text_fallback_0".to_string(),
        name: name.to_string(),
        arguments,
    })
}

/// Convert a generic [`ToolCallInvocation`] into a typed [`RepairToolAction`].
pub fn parse_repair_tool_call(call: &ToolCallInvocation) -> Result<RepairToolAction, TsugiError> {
    let args = &call.arguments;
    match call.name.as_str() {
        "read_repo_file" => {
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| TsugiError::InferenceError("`read_repo_file` missing `path`".into()))?
                .to_string();
            let start_line = parse_optional_usize(args.get("start_line"));
            let end_line = parse_optional_usize(args.get("end_line"));
            Ok(RepairToolAction::ReadRepoFile {
                path,
                start_line,
                end_line,
            })
        }
        "read_file" | "search_code" | "list_files" | "git_show_commit" | "list_all_conflicts" => {
            match tool_call_to_read_only_tool(call)? {
                ReadOnlyToolCall::ReadFile { path, start, end } => {
                    Ok(RepairToolAction::ReadFile { path, start, end })
                }
                ReadOnlyToolCall::SearchCode { query, path } => {
                    Ok(RepairToolAction::SearchCode { query, path })
                }
                ReadOnlyToolCall::SearchRegex {
                    query,
                    path,
                    case_insensitive,
                } => Ok(RepairToolAction::SearchRegex {
                    query,
                    path,
                    case_insensitive,
                }),
                ReadOnlyToolCall::ListFiles { path, pattern } => {
                    Ok(RepairToolAction::ListFiles { path, pattern })
                }
                ReadOnlyToolCall::GitShowCommit { sha, path } => {
                    Ok(RepairToolAction::GitShowCommit { sha, path })
                }
                ReadOnlyToolCall::ListAllConflicts => Ok(RepairToolAction::ListAllConflicts),
            }
        }
        "git_inspect" => {
            let cmd = args
                .get("cmd")
                .and_then(|v| v.as_str())
                .ok_or_else(|| TsugiError::InferenceError("`git_inspect` missing `cmd`".into()))?
                .to_string();
            Ok(RepairToolAction::GitInspect { cmd })
        }
        "write_repo_file" => {
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| TsugiError::InferenceError("`write_repo_file` missing `path`".into()))?
                .to_string();
            let content = args
                .get("content")
                .and_then(|v| v.as_str())
                .ok_or_else(|| TsugiError::InferenceError("`write_repo_file` missing `content`".into()))?
                .to_string();
            let rationale = args
                .get("rationale")
                .and_then(|v| v.as_str())
                .unwrap_or("Repair edit")
                .to_string();
            Ok(RepairToolAction::WriteRepoFile {
                path,
                content,
                rationale,
            })
        }
        "patch_repo_file" => {
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| TsugiError::InferenceError("`patch_repo_file` missing `path`".into()))?
                .to_string();
            let search = args
                .get("search")
                .and_then(|v| v.as_str())
                .ok_or_else(|| TsugiError::InferenceError("`patch_repo_file` missing `search`".into()))?
                .to_string();
            let replace = args
                .get("replace")
                .and_then(|v| v.as_str())
                .ok_or_else(|| TsugiError::InferenceError("`patch_repo_file` missing `replace`".into()))?
                .to_string();
            let rationale = args
                .get("rationale")
                .and_then(|v| v.as_str())
                .unwrap_or("Repair patch")
                .to_string();
            Ok(RepairToolAction::PatchRepoFile {
                path,
                search,
                replace,
                rationale,
            })
        }
        "finish_repair" => {
            let summary = args
                .get("summary")
                .and_then(|v| v.as_str())
                .unwrap_or("Completed repair edits")
                .to_string();
            Ok(RepairToolAction::FinishRepair { summary })
        }
        other => Err(TsugiError::InferenceError(format!(
            "Unknown repair tool `{other}`"
        ))),
    }
}

fn parse_submit_merge_call(call: &ToolCallInvocation) -> Result<StructuredMergeResult, TsugiError> {
    serde_json::from_value::<StructuredMergeResult>(call.arguments.clone()).map_err(|e| {
        TsugiError::InferenceError(format!(
            "Invalid `submit_merge_resolution` arguments: {e}"
        ))
    })
}

/// Dispatch a single-turn escalated merge synthesis request using native structured tool calling,
/// falling back cleanly to JSON or fenced-code extraction if the backend emits plain text.
pub fn query_structured_merge_synthesis(
    endpoint: &EscalatedEndpoint,
    system_prompt: &str,
    user_prompt: &str,
    max_tokens: usize,
    config: &TsugiConfig,
) -> Result<StructuredMergeResult, TsugiError> {
    let tools = single_turn_merge_tools();
    let conversation = [ToolTurnMessage::User(user_prompt.to_string())];
    let payload = build_tool_request_payload(
        endpoint,
        system_prompt,
        &conversation,
        &tools,
        ToolChoiceMode::Required,
        max_tokens,
    );

    let val = send_protocol_json(endpoint, &payload, config)?;
    let resp = parse_tool_turn_response(endpoint.protocol, &val)?;

    if let Some(call) = resp
        .tool_calls
        .iter()
        .find(|c| c.name == "submit_merge_resolution")
        .or_else(|| resp.tool_calls.first())
    {
        return parse_submit_merge_call(call);
    }

    if let Some(ref text) = resp.text {
        return parse_structured_merge_text(text);
    }

    Err(TsugiError::InferenceError(
        "Escalated merge synthesis returned neither tool_calls nor text".into(),
    ))
}

const MAX_MERGE_TOOL_TURNS: usize = 6;

/// Dispatch an escalated merge synthesis loop with bounded read-only codebase tools
/// (`read_file`, `search_code`, `git_show_commit`, `list_all_conflicts`) alongside
/// `submit_merge_resolution`. Executes up to 6 read-only tool turns before forcing a final
/// `submit_merge_resolution` turn if needed; preserves 1-round-trip latency when the model
/// responds immediately with `submit_merge_resolution` or plain JSON/fenced code.
pub fn query_structured_merge_synthesis_with_tools(
    repo_path: &Path,
    endpoint: &EscalatedEndpoint,
    system_prompt: &str,
    user_prompt: &str,
    max_tokens: usize,
    config: &TsugiConfig,
) -> Result<StructuredMergeResult, TsugiError> {
    let mut tools = single_turn_merge_tools();
    tools.extend(read_only_tool_specs());

    let budgets = resolve_inference_budgets(&InferenceRoute::Escalated(endpoint.clone()), config);
    let mut conversation = vec![ToolTurnMessage::User(user_prompt.to_string())];

    for _turn in 0..MAX_MERGE_TOOL_TURNS {
        let payload = build_tool_request_payload(
            endpoint,
            system_prompt,
            &conversation,
            &tools,
            ToolChoiceMode::Auto,
            max_tokens,
        );
        let val = send_protocol_json(endpoint, &payload, config)?;
        let resp = parse_tool_turn_response(endpoint.protocol, &val)?;

        if let Some(submit_call) = resp
            .tool_calls
            .iter()
            .find(|c| c.name == "submit_merge_resolution")
        {
            return serde_json::from_value::<StructuredMergeResult>(submit_call.arguments.clone())
                .map_err(|e| {
                    TsugiError::InferenceError(format!(
                        "Invalid `submit_merge_resolution` arguments: {e}"
                    ))
                });
        }

        if !resp.tool_calls.is_empty() {
            conversation.push(ToolTurnMessage::Assistant {
                text: resp.text.clone(),
                tool_calls: resp.tool_calls.clone(),
            });
            for tc in &resp.tool_calls {
                let (content, is_error) = if is_read_only_tool_name(&tc.name) {
                    match tool_call_to_read_only_tool(tc) {
                        Ok(ro_call) => crate::read_tools::execute_read_only_tool(
                            repo_path,
                            &ro_call,
                            budgets.inspect_char_limit,
                        ),
                        Err(e) => (e.to_string(), true),
                    }
                } else {
                    (
                        format!(
                            "Unsupported tool `{}` in merge synthesis; call read-only tools or `submit_merge_resolution`",
                            tc.name
                        ),
                        true,
                    )
                };
                conversation.push(ToolTurnMessage::ToolResult {
                    tool_call_id: tc.id.clone(),
                    tool_name: tc.name.clone(),
                    content,
                    is_error,
                });
            }
            continue;
        }

        if let Some(ref text) = resp.text {
            if let Some(fallback_call) = try_parse_text_tool_call(text) {
                if fallback_call.name == "submit_merge_resolution" {
                    return serde_json::from_value::<StructuredMergeResult>(
                        fallback_call.arguments,
                    )
                    .map_err(|e| {
                        TsugiError::InferenceError(format!(
                            "Invalid `submit_merge_resolution` arguments: {e}"
                        ))
                    });
                }
                if is_read_only_tool_name(&fallback_call.name) {
                    let (content, is_error) = match tool_call_to_read_only_tool(&fallback_call) {
                        Ok(ro_call) => crate::read_tools::execute_read_only_tool(
                            repo_path,
                            &ro_call,
                            budgets.inspect_char_limit,
                        ),
                        Err(e) => (e.to_string(), true),
                    };
                    conversation.push(ToolTurnMessage::Assistant {
                        text: resp.text.clone(),
                        tool_calls: vec![fallback_call.clone()],
                    });
                    conversation.push(ToolTurnMessage::ToolResult {
                        tool_call_id: fallback_call.id,
                        tool_name: fallback_call.name,
                        content,
                        is_error,
                    });
                    continue;
                }
            }
            return parse_structured_merge_text(text);
        }

        return Err(TsugiError::InferenceError(
            "Escalated merge synthesis returned neither tool_calls nor text".into(),
        ));
    }

    // Final forced submission turn after MAX_MERGE_TOOL_TURNS tool turns
    let final_tools = single_turn_merge_tools();
    let final_payload = build_tool_request_payload(
        endpoint,
        system_prompt,
        &conversation,
        &final_tools,
        ToolChoiceMode::Required,
        max_tokens,
    );
    let val = send_protocol_json(endpoint, &final_payload, config)?;
    let resp = parse_tool_turn_response(endpoint.protocol, &val)?;

    if let Some(call) = resp
        .tool_calls
        .iter()
        .find(|c| c.name == "submit_merge_resolution")
        .or_else(|| resp.tool_calls.first())
    {
        return serde_json::from_value::<StructuredMergeResult>(call.arguments.clone()).map_err(
            |e| {
                TsugiError::InferenceError(format!(
                    "Invalid `submit_merge_resolution` arguments: {e}"
                ))
            },
        );
    }

    if let Some(ref text) = resp.text {
        return parse_structured_merge_text(text);
    }

    Err(TsugiError::InferenceError(
        "Escalated merge synthesis failed to submit final resolution after tool turns".into(),
    ))
}

fn parse_structured_merge_text(raw: &str) -> Result<StructuredMergeResult, TsugiError> {
    let trimmed = raw.trim();
    if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}'))
        && end >= start
        && let Ok(parsed) = serde_json::from_str::<StructuredMergeResult>(&trimmed[start..=end])
    {
        return Ok(parsed);
    }

    if let Some(code_start) = trimmed.find("```") {
        let after_ticks = &trimmed[code_start + 3..];
        let after_lang = after_ticks
            .find('\n')
            .map(|i| &after_ticks[i + 1..])
            .unwrap_or(after_ticks);
        if let Some(code_end) = after_lang.rfind("```") {
            let code = after_lang[..code_end].trim_end_matches('\n').to_string();
            return Ok(StructuredMergeResult {
                rationale: "Synthesized code from fenced output block".to_string(),
                resolved_code: code,
                confidence: Some(0.85),
            });
        }
    }

    Err(TsugiError::InferenceError(format!(
        "Could not parse escalated merge synthesis response: {raw}"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{
        ConflictEntry, ConflictType, HeadState, WorkingTreeSummary,
    };
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;

    fn sample_state(conflict_count: usize) -> RepoState {
        let conflicts = (0..conflict_count)
            .map(|i| ConflictEntry {
                path: format!("src/f{i}.rs"),
                conflict_type: ConflictType::BothModified,
                primary_hunk: None,
                hunks: vec![],
            })
            .collect();

        RepoState {
            repo_root: PathBuf::from("."),
            head: HeadState::Attached {
                branch: "main".to_string(),
                commit_sha: "abc1234567".to_string(),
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
            branches: vec![],
        }
    }

    struct CapturedRequest {
        path: String,
        headers_lower: String,
        body: Value,
    }

    fn spawn_mock_http_server(
        responses: Vec<Value>,
    ) -> (String, std::thread::JoinHandle<Vec<CapturedRequest>>) {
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

                let mut headers_lower = String::new();
                let mut content_length: usize = 0;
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
                let body: Value =
                    serde_json::from_slice(&body_bytes).unwrap_or(Value::Null);
                captured.push(CapturedRequest {
                    path,
                    headers_lower,
                    body,
                });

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
    fn test_infer_protocol_auto_and_explicit() {
        assert_eq!(
            infer_protocol("https://api.anthropic.com", None),
            BackendProtocol::Anthropic
        );
        assert_eq!(
            infer_protocol("https://generativelanguage.googleapis.com", None),
            BackendProtocol::Gemini
        );
        assert_eq!(
            infer_protocol("http://127.0.0.1:11434/v1", None),
            BackendProtocol::OpenAiCompatible
        );
        assert_eq!(
            infer_protocol("https://my-proxy.internal", Some(BackendProtocol::Anthropic)),
            BackendProtocol::Anthropic
        );
    }

    #[test]
    fn test_select_inference_route_matrix() {
        let clean = sample_state(0);
        let one_conflict = sample_state(1);
        let multi_conflict = sample_state(2);

        // 1. Both unset -> always Local1_5B
        let cfg_local = TsugiConfig::default();
        assert_eq!(
            select_inference_route(EscalationTaskKind::SimpleGitOrDiagnose, &clean, &cfg_local),
            InferenceRoute::Local1_5B
        );
        assert_eq!(
            select_inference_route(EscalationTaskKind::SemanticConflict, &one_conflict, &cfg_local),
            InferenceRoute::Local1_5B
        );

        // 2. merge_api_base set + openai_api_base unset
        let mut cfg_hybrid = TsugiConfig {
            merge_api_base: Some("https://api.anthropic.com".to_string()),
            merge_model: Some("claude-sonnet-4-20250514".to_string()),
            ..Default::default()
        };

        assert_eq!(
            select_inference_route(EscalationTaskKind::SimpleGitOrDiagnose, &clean, &cfg_hybrid),
            InferenceRoute::Local1_5B
        );
        assert_eq!(
            select_inference_route(EscalationTaskKind::SplitOrExplain, &clean, &cfg_hybrid),
            InferenceRoute::Local1_5B
        );
        assert_eq!(
            select_inference_route(EscalationTaskKind::AgentPlanning, &clean, &cfg_hybrid),
            InferenceRoute::Local1_5B
        );

        // Conflicts / repair escalate to merge_api_base
        match select_inference_route(EscalationTaskKind::AgentPlanning, &multi_conflict, &cfg_hybrid) {
            InferenceRoute::Escalated(ep) => {
                assert_eq!(ep.protocol, BackendProtocol::Anthropic);
                assert_eq!(ep.model, "claude-sonnet-4-20250514");
                assert!(ep.source_is_merge_config);
            }
            other => panic!("Expected Escalated route, got {other:?}"),
        }
        assert!(matches!(
            select_inference_route(EscalationTaskKind::SemanticConflict, &one_conflict, &cfg_hybrid),
            InferenceRoute::Escalated(_)
        ));
        assert!(matches!(
            select_inference_route(EscalationTaskKind::MultiFileMerge, &multi_conflict, &cfg_hybrid),
            InferenceRoute::Escalated(_)
        ));
        assert!(matches!(
            select_inference_route(EscalationTaskKind::FailedVerificationRepair, &clean, &cfg_hybrid),
            InferenceRoute::Escalated(_)
        ));

        // 3. Disabling individual gates keeps those tasks on Local1_5B
        cfg_hybrid.escalate_semantic_conflicts = false;
        cfg_hybrid.escalate_multi_file_merges = false;
        cfg_hybrid.escalate_failed_repairs = false;
        assert_eq!(
            select_inference_route(EscalationTaskKind::SemanticConflict, &one_conflict, &cfg_hybrid),
            InferenceRoute::Local1_5B
        );
        assert_eq!(
            select_inference_route(EscalationTaskKind::MultiFileMerge, &multi_conflict, &cfg_hybrid),
            InferenceRoute::Local1_5B
        );
        assert_eq!(
            select_inference_route(EscalationTaskKind::FailedVerificationRepair, &clean, &cfg_hybrid),
            InferenceRoute::Local1_5B
        );

        // 4. openai_api_base set (without llama_server_url) routes AgentPlanning & SplitOrExplain
        let mut cfg_openai = TsugiConfig {
            openai_api_base: Some("http://127.0.0.1:11434/v1".to_string()),
            openai_model: Some("qwen2.5-coder:14b".to_string()),
            ..Default::default()
        };
        assert!(matches!(
            select_inference_route(EscalationTaskKind::AgentPlanning, &clean, &cfg_openai),
            InferenceRoute::Escalated(_)
        ));
        assert!(matches!(
            select_inference_route(EscalationTaskKind::SplitOrExplain, &clean, &cfg_openai),
            InferenceRoute::Escalated(_)
        ));
        // If llama_server_url is also set, non-conflict AgentPlanning stays local
        cfg_openai.llama_server_url = Some("http://127.0.0.1:8089".to_string());
        assert_eq!(
            select_inference_route(EscalationTaskKind::AgentPlanning, &clean, &cfg_openai),
            InferenceRoute::Local1_5B
        );
    }

    #[test]
    fn test_openai_native_tools_and_json_fallback() {
        let resp_tool = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_abc",
                        "type": "function",
                        "function": {
                            "name": "git_inspect",
                            "arguments": "{\"thought\":\"need diff\",\"cmds\":[\"git diff\"]}"
                        }
                    }]
                }
            }]
        });
        let resp_fallback = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "{\"action\":\"REPLY\",\"thought\":\"clean\",\"reply\":\"Already up to date.\"}"
                }
            }]
        });

        let (url, handle) = spawn_mock_http_server(vec![resp_tool, resp_fallback]);
        let cfg = TsugiConfig {
            merge_api_key: Some("sk-openai-test".to_string()),
            ..Default::default()
        };
        let ep = EscalatedEndpoint {
            base_url: format!("{url}/v1"),
            model: "gpt-4o".to_string(),
            protocol: BackendProtocol::OpenAiCompatible,
            api_key_env: None,
            inline_api_key: cfg.merge_api_key.clone(),
            context_tokens: 32768,
            generation_tokens: 4096,
            max_agent_steps: 12,
            source_is_merge_config: true,
        };
        let state = sample_state(1);

        let d1 = query_agent_step_native(&ep, &state, "check merge", &[], &[], None, true, &cfg)
            .expect("tool call decision");
        match d1 {
            AgentDecision::Inspect { thought, cmds } => {
                assert_eq!(thought, "need diff");
                assert_eq!(cmds, vec!["git diff"]);
            }
            other => panic!("Expected Inspect, got {other:?}"),
        }

        let d2 = query_agent_step_native(&ep, &state, "status?", &[], &[], None, false, &cfg)
            .expect("json content fallback decision");
        match d2 {
            AgentDecision::Reply { reply, .. } => {
                assert_eq!(reply, "Already up to date.");
            }
            other => panic!("Expected Reply, got {other:?}"),
        }

        let reqs = handle.join().unwrap();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].path, "/v1/chat/completions");
        assert!(reqs[0].headers_lower.contains("authorization: bearer sk-openai-test"));
        assert!(reqs[0].body["tools"].is_array());
        assert_eq!(reqs[0].body["tool_choice"], "required");
        // allow_clarification == false omits ask_clarification
        let tool_names: Vec<&str> = reqs[1].body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["function"]["name"].as_str())
            .collect();
        assert!(!tool_names.contains(&"ask_clarification"));
    }

    #[test]
    fn test_anthropic_x_api_key_and_tool_use_repair_loop() {
        let resp_patch = json!({
            "id": "msg_1",
            "content": [
                { "type": "text", "text": "Fixing caller" },
                {
                    "type": "tool_use",
                    "id": "toolu_123",
                    "name": "patch_repo_file",
                    "input": {
                        "path": "src/caller.rs",
                        "search": "foo(1)",
                        "replace": "foo(1, 2)",
                        "rationale": "Match updated arity"
                    }
                }
            ]
        });
        let resp_finish = json!({
            "id": "msg_2",
            "content": [{
                "type": "tool_use",
                "id": "toolu_456",
                "name": "finish_repair",
                "input": { "summary": "Updated caller.rs" }
            }]
        });

        let (url, handle) = spawn_mock_http_server(vec![resp_patch, resp_finish]);
        let cfg = TsugiConfig {
            merge_api_key: Some("sk-ant-test".to_string()),
            ..Default::default()
        };
        let ep = EscalatedEndpoint {
            base_url: url,
            model: "claude-sonnet-4-20250514".to_string(),
            protocol: BackendProtocol::Anthropic,
            api_key_env: None,
            inline_api_key: cfg.merge_api_key.clone(),
            context_tokens: 32768,
            generation_tokens: 4096,
            max_agent_steps: 12,
            source_is_merge_config: true,
        };

        let mut convo = vec![ToolTurnMessage::User("Fix compile error".to_string())];
        let turn1 = query_merge_or_repair_tools(&ep, "Repair system", &convo, 4096, &cfg).unwrap();
        assert_eq!(turn1.tool_calls.len(), 1);
        let action1 = parse_repair_tool_call(&turn1.tool_calls[0]).unwrap();
        assert_eq!(
            action1,
            RepairToolAction::PatchRepoFile {
                path: "src/caller.rs".to_string(),
                search: "foo(1)".to_string(),
                replace: "foo(1, 2)".to_string(),
                rationale: "Match updated arity".to_string(),
            }
        );

        convo.push(ToolTurnMessage::Assistant {
            text: turn1.text,
            tool_calls: turn1.tool_calls.clone(),
        });
        convo.push(ToolTurnMessage::ToolResult {
            tool_call_id: turn1.tool_calls[0].id.clone(),
            tool_name: "patch_repo_file".to_string(),
            content: "Patched src/caller.rs".to_string(),
            is_error: false,
        });

        let turn2 = query_merge_or_repair_tools(&ep, "Repair system", &convo, 4096, &cfg).unwrap();
        let action2 = parse_repair_tool_call(&turn2.tool_calls[0]).unwrap();
        assert_eq!(
            action2,
            RepairToolAction::FinishRepair {
                summary: "Updated caller.rs".to_string()
            }
        );

        let reqs = handle.join().unwrap();
        assert_eq!(reqs[0].path, "/v1/messages");
        assert!(reqs[0].headers_lower.contains("x-api-key: sk-ant-test"));
        assert!(reqs[0].headers_lower.contains("anthropic-version: 2023-06-01"));
        assert_eq!(reqs[0].body["system"], "Repair system");
        assert!(reqs[0].body["tools"][0]["input_schema"].is_object());
        // Turn 2 sends tool_result inside user message
        assert_eq!(reqs[1].body["messages"][2]["role"], "user");
        assert_eq!(reqs[1].body["messages"][2]["content"][0]["type"], "tool_result");
        assert_eq!(
            reqs[1].body["messages"][2]["content"][0]["tool_use_id"],
            "toolu_123"
        );
    }

    #[test]
    fn test_gemini_function_declarations_and_function_call() {
        let resp = json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{
                        "functionCall": {
                            "name": "propose_plan",
                            "args": {
                                "root_cause": "Diverged branch",
                                "risk_tier": "MUTATING_SAFE",
                                "execution_steps": [{
                                    "cmd": "git rebase origin/main",
                                    "explanation": "Rebase onto origin/main"
                                }],
                                "rollback_cmd": "git rebase --abort",
                                "confidence": 0.95
                            }
                        }
                    }]
                }
            }]
        });

        let (url, handle) = spawn_mock_http_server(vec![resp]);
        let cfg = TsugiConfig {
            merge_api_key: Some("gem-key-123".to_string()),
            ..Default::default()
        };
        let ep = EscalatedEndpoint {
            base_url: url,
            model: "gemini-2.5-pro".to_string(),
            protocol: BackendProtocol::Gemini,
            api_key_env: None,
            inline_api_key: cfg.merge_api_key.clone(),
            context_tokens: 32768,
            generation_tokens: 4096,
            max_agent_steps: 12,
            source_is_merge_config: true,
        };
        let state = sample_state(0);

        let decision =
            query_agent_step_native(&ep, &state, "rebase on main", &[], &[], None, true, &cfg)
                .unwrap();
        match decision {
            AgentDecision::Plan(plan) => {
                assert_eq!(plan.root_cause, "Diverged branch");
                assert_eq!(plan.risk_tier, RiskTier::MutatingSafe);
                assert_eq!(plan.execution_steps[0].cmd, "git rebase origin/main");
                assert_eq!(plan.confidence, 0.95);
            }
            other => panic!("Expected Plan, got {other:?}"),
        }

        let reqs = handle.join().unwrap();
        assert_eq!(reqs[0].path, "/v1beta/models/gemini-2.5-pro:generateContent");
        assert!(reqs[0].headers_lower.contains("x-goog-api-key: gem-key-123"));
        assert!(reqs[0].body["tools"][0]["functionDeclarations"].is_array());
        // Verify additionalProperties was stripped for Gemini compatibility
        let body_str = reqs[0].body.to_string();
        assert!(!body_str.contains("additionalProperties"));
    }

    #[test]
    fn test_query_plain_completion_across_all_three_protocols() {
        let openai_resp = json!({
            "choices": [{ "message": { "content": "OpenAI plain reply" } }]
        });
        let anthropic_resp = json!({
            "content": [{ "type": "text", "text": "Anthropic plain reply" }]
        });
        let gemini_resp = json!({
            "candidates": [{
                "content": { "parts": [{ "text": "Gemini plain reply" }] }
            }]
        });

        let (url, handle) =
            spawn_mock_http_server(vec![openai_resp, anthropic_resp, gemini_resp]);
        let cfg = TsugiConfig {
            merge_api_key: Some("plain-key".to_string()),
            ..Default::default()
        };

        for (proto, model, expected) in [
            (BackendProtocol::OpenAiCompatible, "gpt-4o", "OpenAI plain reply"),
            (BackendProtocol::Anthropic, "claude-sonnet-4-20250514", "Anthropic plain reply"),
            (BackendProtocol::Gemini, "gemini-2.5-pro", "Gemini plain reply"),
        ] {
            let ep = EscalatedEndpoint {
                base_url: url.clone(),
                model: model.to_string(),
                protocol: proto,
                api_key_env: None,
                inline_api_key: cfg.merge_api_key.clone(),
                context_tokens: 32768,
                generation_tokens: 2048,
                max_agent_steps: 12,
                source_is_merge_config: true,
            };
            let out = query_plain_completion(&ep, "sys", "usr", 512, &cfg).unwrap();
            assert_eq!(out, expected);
        }

        let reqs = handle.join().unwrap();
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[0].path, "/chat/completions");
        assert_eq!(reqs[1].path, "/v1/messages");
        assert_eq!(reqs[2].path, "/v1beta/models/gemini-2.5-pro:generateContent");
    }

    #[test]
    fn test_structured_merge_synthesis_tool_and_text_fallback() {
        let tool_resp = json!({
            "choices": [{
                "message": {
                    "content": null,
                    "tool_calls": [{
                        "id": "call_m1",
                        "type": "function",
                        "function": {
                            "name": "submit_merge_resolution",
                            "arguments": "{\"rationale\":\"Combined both imports\",\"resolved_code\":\"use a;\\nuse b;\",\"confidence\":0.94}"
                        }
                    }]
                }
            }]
        });
        let text_resp = json!({
            "choices": [{
                "message": {
                    "content": "```rust\nfn merged() {}\n```"
                }
            }]
        });

        let (url, _handle) = spawn_mock_http_server(vec![tool_resp, text_resp]);
        let cfg = TsugiConfig::default();
        let ep = EscalatedEndpoint {
            base_url: url,
            model: "qwen2.5-coder:14b".to_string(),
            protocol: BackendProtocol::OpenAiCompatible,
            api_key_env: None,
            inline_api_key: None,
            context_tokens: 32768,
            generation_tokens: 4096,
            max_agent_steps: 12,
            source_is_merge_config: true,
        };

        let r1 = query_structured_merge_synthesis(&ep, "sys", "usr", 4096, &cfg).unwrap();
        assert_eq!(r1.rationale, "Combined both imports");
        assert_eq!(r1.resolved_code, "use a;\nuse b;");
        assert_eq!(r1.confidence, Some(0.94));

        let r2 = query_structured_merge_synthesis(&ep, "sys", "usr", 4096, &cfg).unwrap();
        assert_eq!(r2.resolved_code, "fn merged() {}");
    }

    #[test]
    fn test_openai_empty_tool_arguments_parse_as_empty_object() {
        for raw_args in ["", "   ", "null"] {
            let payload = json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [{
                            "id": "call_empty",
                            "type": "function",
                            "function": {
                                "name": "finish_repair",
                                "arguments": raw_args
                            }
                        }]
                    }
                }]
            });
            let parsed =
                parse_tool_turn_response(BackendProtocol::OpenAiCompatible, &payload)
                    .expect("empty/null tool_call arguments should parse as {}");
            assert_eq!(parsed.tool_calls.len(), 1);
            assert_eq!(parsed.tool_calls[0].name, "finish_repair");
            assert_eq!(parsed.tool_calls[0].arguments, json!({}));
        }
    }

    #[test]
    fn test_query_agent_step_native_respects_endpoint_context_tokens() {
        use crate::types::ConflictHunk;

        let mut large_state = sample_state(6);
        for (i, c) in large_state.conflicts.iter_mut().enumerate() {
            let raw_lines: Vec<String> = (0..60)
                .map(|l| format!("conflict_{i}_line_{l}_with_extra_padding_text_for_size"))
                .collect();
            c.primary_hunk = Some(ConflictHunk {
                file_path: c.path.clone(),
                ours_branch: "HEAD".to_string(),
                theirs_branch: "feature".to_string(),
                ours_content: vec![],
                theirs_content: vec![],
                raw_lines,
                total_lines: 60,
            });
        }
        large_state.branches = (0..50).map(|i| format!("feature/very-long-branch-name-{i}")).collect();
        // Confirm the uncapped expanded fact sheet exceeds 4096 chars
        assert!(large_state.to_fact_sheet_expanded(64_000).len() > 8_000);

        let resp = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {
                            "name": "reply",
                            "arguments": "{\"thought\":\"ok\",\"reply\":\"done\"}"
                        }
                    }]
                }
            }]
        });
        let (url, handle) = spawn_mock_http_server(vec![resp]);
        let cfg = TsugiConfig::default();
        let ep = EscalatedEndpoint {
            base_url: url,
            model: "gpt-4o".to_string(),
            protocol: BackendProtocol::OpenAiCompatible,
            api_key_env: None,
            inline_api_key: None,
            context_tokens: 4096,
            generation_tokens: 1024,
            max_agent_steps: 12,
            source_is_merge_config: true,
        };

        let _ = query_agent_step_native(
            &ep,
            &large_state,
            "inspect",
            &[],
            &[],
            None,
            true,
            &cfg,
        )
        .unwrap();

        let reqs = handle.join().unwrap();
        let sent_user_prompt = reqs[0].body["messages"][1]["content"].as_str().unwrap();
        // Fact sheet is bounded to 4096 chars plus the short USER_INTENT suffix
        assert!(
            sent_user_prompt.len() <= 4_200,
            "expected prompt bounded by endpoint.context_tokens=4096, got {} chars",
            sent_user_prompt.len()
        );
    }

    #[test]
    fn test_read_only_tool_schemas_gemini_compatible() {
        let specs = read_only_tool_specs();
        let names: Vec<&str> = specs.iter().map(|s| s.name).collect();
        assert_eq!(
            names,
            vec![
                "read_file",
                "search_code",
                "list_files",
                "git_show_commit",
                "list_all_conflicts"
            ]
        );

        let ep = EscalatedEndpoint {
            base_url: "https://generativelanguage.googleapis.com".to_string(),
            model: "gemini-2.5-pro".to_string(),
            protocol: BackendProtocol::Gemini,
            api_key_env: None,
            inline_api_key: None,
            context_tokens: 32768,
            generation_tokens: 4096,
            max_agent_steps: 12,
            source_is_merge_config: true,
        };

        let all_planning = agent_planning_tools(true);
        let payload = build_tool_request_payload(
            &ep,
            ESCALATED_AGENT_SYSTEM_PROMPT,
            &[ToolTurnMessage::User("check repo".to_string())],
            &all_planning,
            ToolChoiceMode::Required,
            1024,
        );
        let serialized = payload.to_string();
        assert!(!serialized.contains("additionalProperties"));
        assert!(!serialized.contains("$ref"));
        assert!(!serialized.contains("oneOf"));
        assert!(!serialized.contains("anyOf"));
        assert!(!serialized.contains("allOf"));

        let decl_names: Vec<&str> = payload["tools"][0]["functionDeclarations"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|d| d["name"].as_str())
            .collect();
        for expected in [
            "read_file",
            "search_code",
            "git_show_commit",
            "list_all_conflicts",
            "git_inspect",
            "propose_plan",
        ] {
            assert!(
                decl_names.contains(&expected),
                "missing Gemini declaration `{expected}`"
            );
        }
    }

    #[test]
    fn test_mixed_parallel_tool_calls_prioritize_read_only_tools_up_to_five() {
        let resp = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "Checking code before planning",
                    "tool_calls": [
                        {
                            "id": "tc0",
                            "type": "function",
                            "function": {
                                "name": "git_inspect",
                                "arguments": "{\"cmds\":[\"git status\"]}"
                            }
                        },
                        {
                            "id": "tc1",
                            "type": "function",
                            "function": {
                                "name": "read_file",
                                "arguments": "{\"path\":\"src/a.rs\",\"start\":1,\"end\":20}"
                            }
                        },
                        {
                            "id": "tc2",
                            "type": "function",
                            "function": {
                                "name": "search_code",
                                "arguments": "{\"query\":\"foo\"}"
                            }
                        },
                        {
                            "id": "tc3",
                            "type": "function",
                            "function": {
                                "name": "git_show_commit",
                                "arguments": "{\"sha\":\"HEAD\"}"
                            }
                        },
                        {
                            "id": "tc4",
                            "type": "function",
                            "function": {
                                "name": "list_all_conflicts",
                                "arguments": "{}"
                            }
                        },
                        {
                            "id": "tc5",
                            "type": "function",
                            "function": {
                                "name": "read_file",
                                "arguments": "{\"path\":\"src/b.rs\"}"
                            }
                        },
                        {
                            "id": "tc6",
                            "type": "function",
                            "function": {
                                "name": "read_file",
                                "arguments": "{\"path\":\"src/c.rs\"}"
                            }
                        },
                        {
                            "id": "tc7",
                            "type": "function",
                            "function": {
                                "name": "propose_plan",
                                "arguments": "{\"root_cause\":\"x\",\"risk_tier\":\"READ_ONLY\",\"execution_steps\":[{\"cmd\":\"git status\",\"explanation\":\"s\"}],\"rollback_cmd\":\"none\"}"
                            }
                        }
                    ]
                }
            }]
        });

        let (url, _handle) = spawn_mock_http_server(vec![resp]);
        let cfg = TsugiConfig::default();
        let ep = EscalatedEndpoint {
            base_url: url,
            model: "gpt-4o".to_string(),
            protocol: BackendProtocol::OpenAiCompatible,
            api_key_env: None,
            inline_api_key: None,
            context_tokens: 32768,
            generation_tokens: 4096,
            max_agent_steps: 12,
            source_is_merge_config: true,
        };
        let state = sample_state(1);

        let decision =
            query_agent_step_native(&ep, &state, "inspect", &[], &[], None, true, &cfg).unwrap();
        match decision {
            AgentDecision::ReadOnlyTools { thought, calls } => {
                assert_eq!(thought, "Checking code before planning");
                assert_eq!(calls.len(), 5);
                assert_eq!(
                    calls[0],
                    ReadOnlyToolCall::ReadFile {
                        path: "src/a.rs".to_string(),
                        start: Some(1),
                        end: Some(20),
                    }
                );
                assert_eq!(
                    calls[1],
                    ReadOnlyToolCall::SearchCode {
                        query: "foo".to_string(),
                        path: None,
                    }
                );
                assert_eq!(
                    calls[2],
                    ReadOnlyToolCall::GitShowCommit {
                        sha: "HEAD".to_string(),
                        path: None,
                    }
                );
                assert_eq!(calls[3], ReadOnlyToolCall::ListAllConflicts);
                assert_eq!(
                    calls[4],
                    ReadOnlyToolCall::ReadFile {
                        path: "src/b.rs".to_string(),
                        start: None,
                        end: None,
                    }
                );
            }
            other => panic!("Expected ReadOnlyTools, got {other:?}"),
        }
    }

    #[test]
    fn test_agent_step_text_tool_call_fallback() {
        let resp_ro_text = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "{\"name\": \"search_code\", \"arguments\": {\"query\": \"helper_fn\", \"path\": \"src\"}}"
                }
            }]
        });
        let resp_inspect_text = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "Let me inspect:\n{\"tool\": \"git_inspect\", \"input\": {\"thought\": \"check log\", \"cmds\": [\"git log -n 3\"]}}"
                }
            }]
        });

        let (url, _handle) = spawn_mock_http_server(vec![resp_ro_text, resp_inspect_text]);
        let cfg = TsugiConfig::default();
        let ep = EscalatedEndpoint {
            base_url: url,
            model: "qwen2.5-coder:14b".to_string(),
            protocol: BackendProtocol::OpenAiCompatible,
            api_key_env: None,
            inline_api_key: None,
            context_tokens: 32768,
            generation_tokens: 4096,
            max_agent_steps: 12,
            source_is_merge_config: true,
        };
        let state = sample_state(1);

        let d1 =
            query_agent_step_native(&ep, &state, "check", &[], &[], None, true, &cfg).unwrap();
        match d1 {
            AgentDecision::ReadOnlyTools { calls, .. } => {
                assert_eq!(
                    calls,
                    vec![ReadOnlyToolCall::SearchCode {
                        query: "helper_fn".to_string(),
                        path: Some("src".to_string()),
                    }]
                );
            }
            other => panic!("Expected ReadOnlyTools, got {other:?}"),
        }

        let d2 =
            query_agent_step_native(&ep, &state, "check", &[], &[], None, true, &cfg).unwrap();
        match d2 {
            AgentDecision::Inspect { thought, cmds } => {
                assert_eq!(thought, "check log");
                assert_eq!(cmds, vec!["git log -n 3"]);
            }
            other => panic!("Expected Inspect, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_repair_tool_call_all_new_and_legacy_tools() {
        assert_eq!(
            parse_repair_tool_call(&ToolCallInvocation {
                id: "1".into(),
                name: "read_repo_file".into(),
                arguments: json!({"path": "src/a.rs", "start_line": 2, "end_line": 10}),
            })
            .unwrap(),
            RepairToolAction::ReadRepoFile {
                path: "src/a.rs".into(),
                start_line: Some(2),
                end_line: Some(10),
            }
        );

        assert_eq!(
            parse_repair_tool_call(&ToolCallInvocation {
                id: "2".into(),
                name: "read_file".into(),
                arguments: json!({"path": "Cargo.lock", "start": 1, "end": 50}),
            })
            .unwrap(),
            RepairToolAction::ReadFile {
                path: "Cargo.lock".into(),
                start: Some(1),
                end: Some(50),
            }
        );

        assert_eq!(
            parse_repair_tool_call(&ToolCallInvocation {
                id: "3".into(),
                name: "search_code".into(),
                arguments: json!({"query": "compute_v2", "path": "src"}),
            })
            .unwrap(),
            RepairToolAction::SearchCode {
                query: "compute_v2".into(),
                path: Some("src".into()),
            }
        );

        assert_eq!(
            parse_repair_tool_call(&ToolCallInvocation {
                id: "4".into(),
                name: "git_show_commit".into(),
                arguments: json!({"sha": "HEAD~1", "path": "src/lib.rs"}),
            })
            .unwrap(),
            RepairToolAction::GitShowCommit {
                sha: "HEAD~1".into(),
                path: Some("src/lib.rs".into()),
            }
        );

        assert_eq!(
            parse_repair_tool_call(&ToolCallInvocation {
                id: "5".into(),
                name: "list_all_conflicts".into(),
                arguments: json!({}),
            })
            .unwrap(),
            RepairToolAction::ListAllConflicts
        );

        assert_eq!(
            parse_repair_tool_call(&ToolCallInvocation {
                id: "6".into(),
                name: "search_code".into(),
                arguments: json!({"query": "fn foo", "regex": true, "case_insensitive": true, "path": "src"}),
            })
            .unwrap(),
            RepairToolAction::SearchRegex {
                query: "fn foo".into(),
                path: Some("src".into()),
                case_insensitive: true,
            }
        );

        assert_eq!(
            parse_repair_tool_call(&ToolCallInvocation {
                id: "7".into(),
                name: "list_files".into(),
                arguments: json!({"path": "src", "pattern": "*.rs"}),
            })
            .unwrap(),
            RepairToolAction::ListFiles {
                path: Some("src".into()),
                pattern: Some("*.rs".into()),
            }
        );

        let repair_names: Vec<&str> = repair_tool_specs().iter().map(|s| s.name).collect();
        // Legacy `read_repo_file` is kept for parser compatibility, not re-advertised alongside `read_file`.
        assert!(!repair_names.contains(&"read_repo_file"));
        for expected in [
            "read_file",
            "search_code",
            "list_files",
            "git_show_commit",
            "list_all_conflicts",
            "git_inspect",
            "write_repo_file",
            "patch_repo_file",
            "finish_repair",
        ] {
            assert!(repair_names.contains(&expected));
        }
    }

    #[test]
    fn test_structured_merge_synthesis_with_tools_multi_turn_and_forced_final() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/helper.rs"),
            "pub fn helper_sig(x: i32, y: i32) -> i32 { x + y }\n",
        )
        .unwrap();

        // Case 1: Model reads `src/helper.rs` via read_file, then submits final resolution
        let turn1 = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_r1",
                        "type": "function",
                        "function": {
                            "name": "read_file",
                            "arguments": "{\"path\":\"src/helper.rs\",\"start\":1,\"end\":10}"
                        }
                    }]
                }
            }]
        });
        let turn2 = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_submit",
                        "type": "function",
                        "function": {
                            "name": "submit_merge_resolution",
                            "arguments": "{\"rationale\":\"Matched helper_sig arity\",\"resolved_code\":\"helper_sig(1, 2)\",\"confidence\":0.96}"
                        }
                    }]
                }
            }]
        });

        let (url, handle) = spawn_mock_http_server(vec![turn1, turn2]);
        let cfg = TsugiConfig::default();
        let ep = EscalatedEndpoint {
            base_url: url,
            model: "gpt-4o".to_string(),
            protocol: BackendProtocol::OpenAiCompatible,
            api_key_env: None,
            inline_api_key: None,
            context_tokens: 32768,
            generation_tokens: 4096,
            max_agent_steps: 12,
            source_is_merge_config: true,
        };

        let res = query_structured_merge_synthesis_with_tools(
            root, &ep, "sys", "resolve", 4096, &cfg,
        )
        .unwrap();
        assert_eq!(res.resolved_code, "helper_sig(1, 2)");
        assert_eq!(res.rationale, "Matched helper_sig arity");

        let reqs = handle.join().unwrap();
        assert_eq!(reqs.len(), 2);
        // Turn 2 includes tool output from executing `read_file` on `src/helper.rs`
        let messages = reqs[1].body["messages"].as_array().unwrap();
        let tool_msg = messages
            .iter()
            .find(|m| m["role"] == "tool")
            .expect("tool result message");
        assert!(tool_msg["content"]
            .as_str()
            .unwrap()
            .contains("pub fn helper_sig(x: i32, y: i32) -> i32"));

        // Case 2: 6 read-only tool turns trigger forced final `submit_merge_resolution` turn (7 total)
        let mut many_turns: Vec<Value> = (0..6)
            .map(|i| {
                json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": null,
                            "tool_calls": [{
                                "id": format!("call_loop_{i}"),
                                "type": "function",
                                "function": {
                                    "name": "search_code",
                                    "arguments": "{\"query\":\"helper_sig\"}"
                                }
                            }]
                        }
                    }]
                })
            })
            .collect();
        many_turns.push(json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_forced",
                        "type": "function",
                        "function": {
                            "name": "submit_merge_resolution",
                            "arguments": "{\"rationale\":\"Forced final turn\",\"resolved_code\":\"helper_sig(3, 4)\"}"
                        }
                    }]
                }
            }]
        }));

        let (url2, handle2) = spawn_mock_http_server(many_turns);
        let ep2 = EscalatedEndpoint {
            base_url: url2,
            ..ep
        };
        let res2 = query_structured_merge_synthesis_with_tools(
            root, &ep2, "sys", "resolve", 4096, &cfg,
        )
        .unwrap();
        assert_eq!(res2.resolved_code, "helper_sig(3, 4)");
        let reqs2 = handle2.join().unwrap();
        assert_eq!(reqs2.len(), 7);
        assert_eq!(reqs2[6].body["tool_choice"], "required");
        assert_eq!(reqs2[6].body["tools"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn test_probe_escalated_endpoint_unconfigured_returns_error() {
        let cfg = TsugiConfig::default();
        let err = probe_escalated_endpoint(&cfg).unwrap_err();
        assert!(err.to_string().contains("set-escalation"));
    }

    #[test]
    fn test_probe_escalated_endpoint_openai_models_and_redaction() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut req_line = String::new();
            reader.read_line(&mut req_line).unwrap();
            let mut auth = String::new();
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap() == 0 || h == "\r\n" || h == "\n" {
                    break;
                }
                if h.to_ascii_lowercase().starts_with("authorization:") {
                    auth = h;
                }
            }
            let body = r#"{"data":[{"id":"qwen2.5-coder:14b"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
            (req_line, auth)
        });

        let cfg = TsugiConfig {
            merge_api_base: Some(format!("http://127.0.0.1:{port}/v1")),
            merge_model: Some("qwen2.5-coder:14b".to_string()),
            merge_api_key: Some("sk-probe-secret-42".to_string()),
            ..Default::default()
        };
        let res = probe_escalated_endpoint(&cfg).unwrap();
        let (req_line, auth) = server.join().unwrap();
        assert!(req_line.starts_with("GET /v1/models "));
        assert!(auth.contains("Bearer sk-probe-secret-42"));
        assert!(res.reachable);
        assert!(res.auth_configured);
        assert_eq!(res.model_listed, Some(true));
        assert!(!res.detail.contains("sk-probe-secret-42"));
    }

    #[test]
    fn test_build_probe_url_all_protocols() {
        let ep_oai = EscalatedEndpoint {
            base_url: "http://127.0.0.1:11434/v1/chat/completions".to_string(),
            model: "qwen2.5-coder:14b".to_string(),
            protocol: BackendProtocol::OpenAiCompatible,
            api_key_env: None,
            inline_api_key: None,
            context_tokens: 32768,
            generation_tokens: 4096,
            max_agent_steps: 12,
            source_is_merge_config: true,
        };
        assert_eq!(build_probe_url(&ep_oai), "http://127.0.0.1:11434/v1/models");

        let ep_ant = EscalatedEndpoint {
            base_url: "https://api.anthropic.com".to_string(),
            protocol: BackendProtocol::Anthropic,
            ..ep_oai.clone()
        };
        assert_eq!(build_probe_url(&ep_ant), "https://api.anthropic.com/v1/models");

        let ep_gem = EscalatedEndpoint {
            base_url: "https://generativelanguage.googleapis.com".to_string(),
            protocol: BackendProtocol::Gemini,
            ..ep_oai
        };
        assert_eq!(
            build_probe_url(&ep_gem),
            "https://generativelanguage.googleapis.com/v1beta/models?pageSize=20"
        );
    }

    #[test]
    fn test_send_protocol_json_redacts_api_key_in_http_error_body() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let secret = "sk-test-leak-guard-9876543210abcdef";
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let body = format!("{{\"error\":\"bad key {secret}\"}}");
            let resp = format!(
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        });

        let endpoint = EscalatedEndpoint {
            base_url: format!("http://{addr}/v1"),
            model: "test-model".to_string(),
            protocol: BackendProtocol::OpenAiCompatible,
            api_key_env: None,
            inline_api_key: Some(secret.to_string()),
            context_tokens: 4096,
            generation_tokens: 512,
            max_agent_steps: 4,
            source_is_merge_config: true,
        };
        let cfg = TsugiConfig {
            merge_api_key: Some(secret.to_string()),
            ..Default::default()
        };

        let err = send_protocol_json(&endpoint, &json!({"ping": true}), &cfg)
            .expect_err("401 response should return error")
            .to_string();
        handle.join().unwrap();

        assert!(!err.contains(secret), "API key leaked in error: {err}");
        assert!(err.contains("[REDACTED]"), "expected [REDACTED] marker in error: {err}");
    }

    fn spawn_raw_http_server(
        responses: Vec<(u16, &'static str, String)>,
    ) -> (String, std::thread::JoinHandle<Vec<CapturedRequest>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind raw mock listener");
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}");

        let handle = std::thread::spawn(move || {
            let mut captured = Vec::new();
            for (status, content_type, body_text) in responses {
                let (mut stream, _) = listener.accept().expect("accept connection");
                let mut reader = BufReader::new(stream.try_clone().unwrap());

                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let path = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();

                let mut headers_lower = String::new();
                let mut content_length: usize = 0;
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
                let body: Value = serde_json::from_slice(&body_bytes).unwrap_or(Value::Null);
                captured.push(CapturedRequest {
                    path,
                    headers_lower,
                    body,
                });

                let status_text = if status == 200 { "OK" } else { "ERROR" };
                let http_resp = format!(
                    "HTTP/1.1 {status} {status_text}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_text.len(),
                    body_text
                );
                stream.write_all(http_resp.as_bytes()).unwrap();
                stream.flush().unwrap();
            }
            captured
        });

        (url, handle)
    }

    #[test]
    fn test_build_streaming_endpoint_url_rewrites_gemini_variants() {
        let ep_root = EscalatedEndpoint {
            base_url: "https://generativelanguage.googleapis.com".to_string(),
            model: "gemini-2.5-pro".to_string(),
            protocol: BackendProtocol::Gemini,
            api_key_env: None,
            inline_api_key: None,
            context_tokens: 32768,
            generation_tokens: 2048,
            max_agent_steps: 12,
            source_is_merge_config: true,
        };
        assert_eq!(
            build_streaming_endpoint_url(&ep_root),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        );

        let ep_full = EscalatedEndpoint {
            base_url: "http://127.0.0.1:9000/v1beta/models/gemini-2.5-pro:generateContent"
                .to_string(),
            ..ep_root
        };
        assert_eq!(
            build_streaming_endpoint_url(&ep_full),
            "http://127.0.0.1:9000/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        );
    }

    #[test]
    fn test_query_plain_completion_streaming_sse_all_three_protocols() {
        let openai_sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"OpenAI \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"stream \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
            "data: [DONE]\n\n"
        )
        .to_string();
        let anthropic_sse = concat!(
            "event: message_start\ndata: {\"type\":\"message_start\"}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Anthropic \"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"stream ok\"}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
        )
        .to_string();
        let gemini_sse = concat!(
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Gemini \"}]}}]}\n\n",
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"stream \"},{\"text\":\"ok\"}]}}]}\n\n"
        )
        .to_string();

        let (url, handle) = spawn_raw_http_server(vec![
            (200, "text/event-stream", openai_sse),
            (200, "text/event-stream", anthropic_sse),
            (200, "text/event-stream", gemini_sse),
        ]);
        let cfg = TsugiConfig {
            merge_api_key: Some("stream-key".to_string()),
            ..Default::default()
        };

        // 1. OpenAI
        let ep_oai = EscalatedEndpoint {
            base_url: format!("{url}/v1"),
            model: "gpt-4o".to_string(),
            protocol: BackendProtocol::OpenAiCompatible,
            api_key_env: None,
            inline_api_key: cfg.merge_api_key.clone(),
            context_tokens: 32768,
            generation_tokens: 2048,
            max_agent_steps: 12,
            source_is_merge_config: true,
        };
        let mut oai_deltas = Vec::new();
        let oai_full =
            query_plain_completion_streaming(&ep_oai, "sys", "usr", 512, &cfg, &mut |d| {
                oai_deltas.push(d.to_string())
            })
            .unwrap();
        assert_eq!(oai_deltas, vec!["OpenAI ", "stream ", "ok"]);
        assert_eq!(oai_full, "OpenAI stream ok");

        // 2. Anthropic
        let ep_ant = EscalatedEndpoint {
            base_url: url.clone(),
            model: "claude-sonnet-4-20250514".to_string(),
            protocol: BackendProtocol::Anthropic,
            ..ep_oai.clone()
        };
        let mut ant_deltas = Vec::new();
        let ant_full =
            query_plain_completion_streaming(&ep_ant, "sys", "usr", 512, &cfg, &mut |d| {
                ant_deltas.push(d.to_string())
            })
            .unwrap();
        assert_eq!(ant_deltas, vec!["Anthropic ", "stream ok"]);
        assert_eq!(ant_full, "Anthropic stream ok");

        // 3. Gemini (with base_url already ending in :generateContent)
        let ep_gem = EscalatedEndpoint {
            base_url: format!("{url}/v1beta/models/gemini-2.5-pro:generateContent"),
            model: "gemini-2.5-pro".to_string(),
            protocol: BackendProtocol::Gemini,
            ..ep_oai
        };
        let mut gem_deltas = Vec::new();
        let gem_full =
            query_plain_completion_streaming(&ep_gem, "sys", "usr", 512, &cfg, &mut |d| {
                gem_deltas.push(d.to_string())
            })
            .unwrap();
        assert_eq!(gem_deltas, vec!["Gemini ", "stream ", "ok"]);
        assert_eq!(gem_full, "Gemini stream ok");

        let reqs = handle.join().unwrap();
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[0].path, "/v1/chat/completions");
        assert_eq!(reqs[0].body["stream"], json!(true));
        assert_eq!(reqs[1].path, "/v1/messages");
        assert_eq!(reqs[1].body["stream"], json!(true));
        assert_eq!(
            reqs[2].path,
            "/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        );
    }

    #[test]
    fn test_query_plain_completion_streaming_non_sse_json_fallback() {
        let json_ct_body = json!({
            "choices": [{ "message": { "content": "Buffered proxy reply" } }]
        })
        .to_string();
        let raw_json_body = json!({
            "content": [{ "type": "text", "text": "Fallback without JSON content-type" }]
        })
        .to_string();

        let (url, _handle) = spawn_raw_http_server(vec![
            (200, "application/json", json_ct_body),
            (200, "text/plain", raw_json_body),
        ]);
        let cfg = TsugiConfig::default();

        let ep_oai = EscalatedEndpoint {
            base_url: url.clone(),
            model: "gpt-4o".to_string(),
            protocol: BackendProtocol::OpenAiCompatible,
            api_key_env: None,
            inline_api_key: None,
            context_tokens: 32768,
            generation_tokens: 2048,
            max_agent_steps: 12,
            source_is_merge_config: true,
        };
        let mut d1 = Vec::new();
        let res1 = query_plain_completion_streaming(&ep_oai, "sys", "usr", 256, &cfg, &mut |d| {
            d1.push(d.to_string())
        })
        .unwrap();
        assert_eq!(d1, vec!["Buffered proxy reply"]);
        assert_eq!(res1, "Buffered proxy reply");

        let ep_ant = EscalatedEndpoint {
            protocol: BackendProtocol::Anthropic,
            ..ep_oai
        };
        let mut d2 = Vec::new();
        let res2 = query_plain_completion_streaming(&ep_ant, "sys", "usr", 256, &cfg, &mut |d| {
            d2.push(d.to_string())
        })
        .unwrap();
        assert_eq!(d2, vec!["Fallback without JSON content-type"]);
        assert_eq!(res2, "Fallback without JSON content-type");
    }

    #[test]
    fn test_query_plain_completion_streaming_sse_errors_and_secret_redaction() {
        let secret = "sk-stream-secret-99887766";
        let ant_err_sse = format!(
            "event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"text_delta\",\"text\":\"partial\"}}}}\n\nevent: error\ndata: {{\"type\":\"error\",\"error\":{{\"message\":\"bad token {secret}\"}}}}\n\n"
        );
        let gem_err_sse = format!(
            "data: {{\"error\":{{\"code\":403,\"message\":\"denied {secret}\"}}}}\n\n"
        );
        let http_err_body = format!("{{\"error\":\"unauthorized {secret}\"}}");

        let (url, _handle) = spawn_raw_http_server(vec![
            (200, "text/event-stream", ant_err_sse),
            (200, "text/event-stream", gem_err_sse),
            (401, "application/json", http_err_body),
        ]);
        let cfg = TsugiConfig {
            merge_api_key: Some(secret.to_string()),
            ..Default::default()
        };

        let ep_ant = EscalatedEndpoint {
            base_url: url.clone(),
            model: "claude-sonnet-4-20250514".to_string(),
            protocol: BackendProtocol::Anthropic,
            api_key_env: None,
            inline_api_key: Some(secret.to_string()),
            context_tokens: 32768,
            generation_tokens: 2048,
            max_agent_steps: 12,
            source_is_merge_config: true,
        };
        let mut ant_chunks = Vec::new();
        let err1 =
            query_plain_completion_streaming(&ep_ant, "sys", "usr", 256, &cfg, &mut |d| {
                ant_chunks.push(d.to_string())
            })
            .unwrap_err()
            .to_string();
        assert_eq!(ant_chunks, vec!["partial"]);
        assert!(!err1.contains(secret), "secret leaked in Anthropic SSE error: {err1}");
        assert!(err1.contains("[REDACTED]"));

        let ep_gem = EscalatedEndpoint {
            protocol: BackendProtocol::Gemini,
            model: "gemini-2.5-pro".to_string(),
            ..ep_ant.clone()
        };
        let err2 = query_plain_completion_streaming(&ep_gem, "sys", "usr", 256, &cfg, &mut |_| {})
            .unwrap_err()
            .to_string();
        assert!(!err2.contains(secret), "secret leaked in Gemini SSE error: {err2}");
        assert!(err2.contains("[REDACTED]"));

        let ep_oai = EscalatedEndpoint {
            protocol: BackendProtocol::OpenAiCompatible,
            model: "gpt-4o".to_string(),
            ..ep_ant
        };
        let err3 = query_plain_completion_streaming(&ep_oai, "sys", "usr", 256, &cfg, &mut |_| {})
            .unwrap_err()
            .to_string();
        assert!(!err3.contains(secret), "secret leaked in HTTP 401 error: {err3}");
        assert!(err3.contains("[REDACTED]"));
    }
}
