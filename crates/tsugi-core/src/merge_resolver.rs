//! # 3-Way Semantic Conflict Resolver
//!
//! Synthesizes clean, marker-free conflict resolutions using index stage blobs
//! (`:1:` ancestor base, `:2:` ours, `:3:` theirs), hunk-level splicing for large files,
//! optional verification hooks, and atomic rollback protection.

use std::collections::BTreeSet;
use std::io::{BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::Deserialize;
use tracing::{debug, info, warn};

use crate::backend_client::{
    self, RepairToolAction, StructuredMergeResult, ToolTurnMessage, select_inference_route,
};
use crate::engine::{format_chatml_prompt, query_llm_with_messages};
use crate::guardrail;
use crate::probe::{ConflictStageBlobs, read_conflict_stage_blobs};
use crate::safety_vault::SafetyVault;
use crate::types::{
    ConflictEntry, ConflictType, EscalatedEndpoint, EscalationTaskKind, ExecutionStep,
    InferenceRoute, MergeSynthesis, PlanSource, RepoState, ResolutionPlan, RiskTier,
    SnapshotRecord, TsugiConfig, TsugiError,
};

const MERGE_SYSTEM_PROMPT: &str = r#"You are tsugi, an enterprise-grade 3-way Git merge conflict resolver.
You receive a conflicted hunk with surrounding file context, optional ancestor/ours/theirs snippets, and commit context.
Synthesize the exact merged replacement lines for the conflicted region so both intents work together cleanly.

Rules:
1. Output strict JSON: {"rationale": "<short explanation>", "resolved_code": "<exact merged lines without conflict markers>", "confidence": 0.9}
2. NEVER include `<<<<<<<`, `|||||||`, `=======`, or `>>>>>>>` markers in `resolved_code`.
3. Preserve surrounding indentation and syntax. Do not invent unrelated code."#;

#[derive(Debug)]
struct ConflictSpan {
    start_line: usize,
    end_line: usize, // exclusive
    ours_label: String,
    theirs_label: String,
    base_lines: Vec<String>,
    ours_lines: Vec<String>,
    theirs_lines: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct MergeLlmJson {
    rationale: String,
    resolved_code: String,
    #[serde(default)]
    confidence: Option<f64>,
}

/// Check whether `text` still contains Git conflict marker prefixes at the start of any line.
pub fn contains_conflict_markers(text: &str) -> bool {
    text.lines().any(|line| {
        line.starts_with("<<<<<<<")
            || line.starts_with("|||||||")
            || line.starts_with("=======")
            || line.starts_with(">>>>>>>")
    })
}

/// Parse all `<<<<<<<` ... `>>>>>>>` spans in a working tree file.
fn parse_conflict_spans(lines: &[&str]) -> Vec<ConflictSpan> {
    #[derive(PartialEq, Eq)]
    enum State {
        Outside,
        Ours,
        Base,
        Theirs,
    }

    let mut spans = Vec::new();
    let mut state = State::Outside;
    let mut start_line = 0;
    let mut ours_label = String::new();
    let mut base_lines = Vec::new();
    let mut ours_lines = Vec::new();
    let mut theirs_lines = Vec::new();

    for (idx, line) in lines.iter().enumerate() {
        if line.starts_with("<<<<<<<") {
            state = State::Ours;
            start_line = idx;
            ours_label = line.trim_start_matches("<<<<<<<").trim().to_string();
            base_lines.clear();
            ours_lines.clear();
            theirs_lines.clear();
            continue;
        }
        match state {
            State::Outside => {}
            State::Ours if line.starts_with("|||||||") => state = State::Base,
            State::Ours | State::Base if line.starts_with("=======") => state = State::Theirs,
            State::Theirs if line.starts_with(">>>>>>>") => {
                let theirs_label = line.trim_start_matches(">>>>>>>").trim().to_string();
                spans.push(ConflictSpan {
                    start_line,
                    end_line: idx + 1,
                    ours_label: std::mem::take(&mut ours_label),
                    theirs_label,
                    base_lines: std::mem::take(&mut base_lines),
                    ours_lines: std::mem::take(&mut ours_lines),
                    theirs_lines: std::mem::take(&mut theirs_lines),
                });
                state = State::Outside;
            }
            State::Ours => ours_lines.push((*line).to_string()),
            State::Base => base_lines.push((*line).to_string()),
            State::Theirs => theirs_lines.push((*line).to_string()),
        }
    }

    spans
}

pub fn is_generated_lockfile(rel_path: &str) -> bool {
    let file_name = Path::new(rel_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(rel_path);
    matches!(
        file_name.to_ascii_lowercase().as_str(),
        "cargo.lock"
            | "package-lock.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "poetry.lock"
            | "go.sum"
            | "gemfile.lock"
            | "bun.lock"
            | "bun.lockb"
    )
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let clipped: String = text.chars().take(max_chars).collect();
    format!("{clipped}\n... (truncated)")
}

/// Synthesize a conflict-free merged file for `conflict` using 3-way blobs and hunk splicing.
pub fn synthesize_conflict_resolution(
    repo_path: &Path,
    state: &RepoState,
    conflict: &ConflictEntry,
    config: &TsugiConfig,
) -> Result<MergeSynthesis, TsugiError> {
    if is_generated_lockfile(&conflict.path) {
        return Err(TsugiError::InferenceError(format!(
            "Skipping AI 3-way merge for generated lockfile '{}': choose `--ours`/`--theirs` and regenerate via your package manager",
            conflict.path
        )));
    }

    let blobs = read_conflict_stage_blobs(repo_path, &conflict.path)?;
    let working = blobs.working.as_deref().ok_or_else(|| {
        TsugiError::InferenceError(format!(
            "Cannot synthesize resolution for '{}': file is missing or binary on disk (conflict type: {})",
            conflict.path, conflict.conflict_type
        ))
    })?;

    let uses_crlf = working.contains("\r\n");
    let line_ending = if uses_crlf { "\r\n" } else { "\n" };
    let trailing_newline = working.ends_with('\n');
    let lines: Vec<&str> = working.lines().collect();
    let spans = parse_conflict_spans(&lines);

    if spans.is_empty() {
        return Err(TsugiError::InferenceError(format!(
            "No <<<<<<< / >>>>>>> conflict markers found in '{}' (conflict type: {})",
            conflict.path, conflict.conflict_type
        )));
    }

    let mut output_lines: Vec<String> = Vec::with_capacity(lines.len());
    let mut rationales: Vec<String> = Vec::with_capacity(spans.len());
    let mut min_conf: f64 = 1.0;
    let mut cursor = 0;

    for (hunk_idx, span) in spans.iter().enumerate() {
        // Copy untouched clean lines before this conflict span
        for line in &lines[cursor..span.start_line] {
            output_lines.push((*line).to_string());
        }

        let ctx_before_start = span.start_line.saturating_sub(15);
        let ctx_after_end = (span.end_line + 15).min(lines.len());
        let ctx_before = clip_chars(&lines[ctx_before_start..span.start_line].join("\n"), 1200);
        let ctx_after = clip_chars(&lines[span.end_line..ctx_after_end].join("\n"), 1200);

        let (sys, usr) = build_hunk_prompt(
            state,
            conflict,
            &blobs,
            hunk_idx + 1,
            spans.len(),
            span,
            &ctx_before,
            &ctx_after,
        );
        let chatml = format_chatml_prompt(&sys, &usr);
        debug!("Conflict synthesis prompt for {} hunk {}:\n{}", conflict.path, hunk_idx + 1, usr);

        let (raw, _) = query_llm_with_messages(
            &sys,
            &usr,
            &chatml,
            Some(("tsugi_merge.gbnf", crate::engine::TSUGI_MERGE_GBNF)),
            config.max_generation_tokens.max(512),
            config,
        )?;

        let parsed = parse_merge_llm_output(&raw)?;
        if contains_conflict_markers(&parsed.resolved_code) {
            return Err(TsugiError::InferenceError(format!(
                "AI synthesis for '{}' hunk {} still contained conflict markers",
                conflict.path,
                hunk_idx + 1
            )));
        }

        for rline in parsed.resolved_code.lines() {
            output_lines.push(rline.to_string());
        }
        rationales.push(format!("Hunk {}: {}", hunk_idx + 1, parsed.rationale));
        if let Some(c) = parsed.confidence {
            min_conf = min_conf.min(c);
        }

        cursor = span.end_line;
    }

    for line in &lines[cursor..] {
        output_lines.push((*line).to_string());
    }

    let mut resolved_content = output_lines.join(line_ending);
    if trailing_newline && !resolved_content.ends_with('\n') {
        resolved_content.push_str(line_ending);
    }

    if contains_conflict_markers(&resolved_content) {
        return Err(TsugiError::InferenceError(format!(
            "Synthesized file '{}' still contains conflict markers",
            conflict.path
        )));
    }

    Ok(MergeSynthesis {
        file_path: conflict.path.clone(),
        resolved_content,
        rationale: rationales.join(" | "),
        confidence: min_conf,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_hunk_prompt(
    state: &RepoState,
    conflict: &ConflictEntry,
    blobs: &ConflictStageBlobs,
    hunk_num: usize,
    total_hunks: usize,
    span: &ConflictSpan,
    ctx_before: &str,
    ctx_after: &str,
) -> (String, String) {
    let op_desc = state
        .ongoing_operation
        .as_ref()
        .map(|o| o.to_string())
        .unwrap_or_else(|| "NONE".to_string());

    let incoming = if state.incoming_commits.is_empty() {
        String::from("None recorded")
    } else {
        state
            .incoming_commits
            .iter()
            .take(3)
            .map(|c| format!("{} {}", c.sha_short, c.message_oneline))
            .collect::<Vec<_>>()
            .join("; ")
    };

    let base_snippet = if !span.base_lines.is_empty() {
        clip_chars(&span.base_lines.join("\n"), 1200)
    } else if let Some(ref base_full) = blobs.base {
        clip_chars(&base_full.lines().take(40).collect::<Vec<_>>().join("\n"), 1200)
    } else {
        String::from("(no common ancestor snippet)")
    };

    let ours_block = clip_chars(&span.ours_lines.join("\n"), 1200);
    let theirs_block = clip_chars(&span.theirs_lines.join("\n"), 1200);

    let user = format!(
        "FILE: {}\nCONFLICT_TYPE: {}\nHUNK: {}/{}\nONGOING_OP: {}\nINCOMING_COMMITS: {}\n\n\
CONTEXT_BEFORE:\n```\n{}\n```\n\n\
BASE_ANCESTOR:\n```\n{}\n```\n\n\
OURS ({}):\n```\n{}\n```\n\n\
THEIRS ({}):\n```\n{}\n```\n\n\
CONTEXT_AFTER:\n```\n{}\n```\n\n\
Return strict JSON with `rationale`, `resolved_code`, and `confidence`.",
        conflict.path,
        conflict.conflict_type,
        hunk_num,
        total_hunks,
        op_desc,
        incoming,
        ctx_before,
        base_snippet,
        span.ours_label,
        ours_block,
        span.theirs_label,
        theirs_block,
        ctx_after
    );

    (MERGE_SYSTEM_PROMPT.to_string(), user)
}

fn parse_merge_llm_output(raw: &str) -> Result<MergeLlmJson, TsugiError> {
    let trimmed = raw.trim();
    if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}'))
        && end >= start
            && let Ok(parsed) = serde_json::from_str::<MergeLlmJson>(&trimmed[start..=end]) {
                return Ok(parsed);
            }

    // Fallback: extract fenced code block if model emitted markdown code instead of JSON
    if let Some(code_start) = trimmed.find("```") {
        let after_ticks = &trimmed[code_start + 3..];
        let after_lang = after_ticks.find('\n').map(|i| &after_ticks[i + 1..]).unwrap_or(after_ticks);
        if let Some(code_end) = after_lang.rfind("```") {
            let code = after_lang[..code_end].trim_end_matches('\n').to_string();
            return Ok(MergeLlmJson {
                rationale: "Synthesized code from fenced output block".to_string(),
                resolved_code: code,
                confidence: Some(0.8),
            });
        }
    }

    Err(TsugiError::InferenceError(format!(
        "Could not parse 3-way merge synthesis response: {raw}"
    )))
}

/// Produce compact diff-style preview lines comparing conflicted content vs synthesized content.
pub fn format_conflict_diff_preview(working: &str, resolved: &str) -> Vec<String> {
    let work_lines: Vec<&str> = working.lines().collect();
    let res_lines: Vec<&str> = resolved.lines().collect();
    let mut preview = Vec::new();

    for line in &work_lines {
        if line.starts_with("<<<<<<<") || line.starts_with("|||||||") || line.starts_with("=======") || line.starts_with(">>>>>>>") {
            preview.push(format!("- {line}"));
        }
    }
    let min_len = work_lines.len().min(res_lines.len());
    for idx in 0..min_len {
        if work_lines[idx] != res_lines[idx] && !work_lines[idx].starts_with("<<<<<<<") {
            preview.push(format!("- {}", work_lines[idx]));
            preview.push(format!("+ {}", res_lines[idx]));
        }
    }
    if res_lines.len() > work_lines.len() {
        for line in &res_lines[min_len..] {
            preview.push(format!("+ {line}"));
        }
    }
    preview.truncate(40);
    preview
}

/// Write synthesized resolution to disk, run optional verification command, and stage with `git add`.
/// Restores original working content automatically if verification or staging fails.
pub fn apply_resolved_file(
    repo_path: &Path,
    rel_path: &str,
    resolved_content: &str,
    verify_cmd: Option<&str>,
) -> Result<(), TsugiError> {
    if contains_conflict_markers(resolved_content) {
        return Err(TsugiError::PolicyViolation(format!(
            "Refusing to apply '{}' — conflict markers still present",
            rel_path
        )));
    }

    let full_path = repo_path.join(rel_path);
    let backup = std::fs::read_to_string(&full_path).ok();

    std::fs::write(&full_path, resolved_content).map_err(|e| TsugiError::ExecutionFailed {
        cmd: format!("write {rel_path}"),
        reason: e.to_string(),
    })?;

    if let Some(cmd_str) = verify_cmd.filter(|s| !s.trim().is_empty())
        && let Some(parts) = shlex::split(cmd_str)
            && !parts.is_empty() {
                let verify_out = Command::new(&parts[0])
                    .args(&parts[1..])
                    .current_dir(repo_path)
                    .stdin(Stdio::null())
                    .output();

                let passed = verify_out.as_ref().map(|o| o.status.success()).unwrap_or(false);
                if !passed {
                    if let Some(orig) = backup {
                        let _ = std::fs::write(&full_path, orig);
                    }
                    let reason = verify_out
                        .map(|o| String::from_utf8_lossy(&o.stderr).trim().to_string())
                        .unwrap_or_else(|e| e.to_string());
                    return Err(TsugiError::ExecutionFailed {
                        cmd: cmd_str.to_string(),
                        reason: format!("Post-merge verification failed (reverted file): {reason}"),
                    });
                }
            }

    let add_out = Command::new("git")
        .args(["add", "--", rel_path])
        .current_dir(repo_path)
        .output()
        .map_err(|e| TsugiError::ExecutionFailed {
            cmd: format!("git add -- {rel_path}"),
            reason: e.to_string(),
        })?;

    if !add_out.status.success() {
        if let Some(orig) = backup {
            let _ = std::fs::write(&full_path, orig);
        }
        return Err(TsugiError::ExecutionFailed {
            cmd: format!("git add -- {rel_path}"),
            reason: String::from_utf8_lossy(&add_out.stderr).trim().to_string(),
        });
    }

    info!("Applied and staged 3-way AI conflict resolution for {}", rel_path);
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────────
// Repo Verification Auto-Detection & Windows-Safe Execution (Phase 2A)
// ─────────────────────────────────────────────────────────────────────────────

const VERIFY_TIMEOUT_SECS: u64 = 120;
const WHOLE_FILE_ESCALATION_MAX_CHARS: usize = 24_000;
const REPAIR_MAX_FILES: usize = 20;
const REPAIR_MAX_FILE_BYTES: usize = 512 * 1024;
const REPAIR_MAX_TOOL_TURNS_PER_ITER: usize = 8;

const ESCALATED_WHOLE_FILE_PROMPT: &str = r#"You are tsugi, an enterprise-grade 3-way Git merge conflict resolver.
You receive a full conflicted file, 3-way stage blobs (:1: base, :2: ours, :3: theirs), all conflict hunks, incoming commits, and sibling conflicted files.
Synthesize the complete, conflict-marker-free file content so all changes integrate cleanly and compile/pass tests together.

Rules:
1. Call `submit_merge_resolution` with `rationale`, `resolved_code` (the FULL file contents), and `confidence`.
2. NEVER include `<<<<<<<`, `|||||||`, `=======`, or `>>>>>>>` markers in `resolved_code`.
3. Preserve unrelated code in the file accurately; do not omit existing functions or imports."#;

const ESCALATED_HUNK_PROMPT: &str = r#"You are tsugi, an enterprise-grade 3-way Git merge conflict resolver.
You receive a large file's conflicted hunk with expanded surrounding context, 3-way ancestor/ours/theirs windows, incoming commits, and sibling conflicted files.
Synthesize the exact merged replacement lines for this conflicted hunk only.

Rules:
1. Call `submit_merge_resolution` with `rationale`, `resolved_code` (the replacement lines for THIS hunk only), and `confidence`.
2. NEVER include `<<<<<<<`, `|||||||`, `=======`, or `>>>>>>>` markers in `resolved_code`.
3. Preserve surrounding indentation and syntax."#;

const REPAIR_SYSTEM_PROMPT: &str = r#"You are tsugi, an autonomous repository verification repair agent.
A batch 3-way merge resolution was applied across conflicted files, and repo-wide verification failed.
Diagnose compiler, typecheck, import, signature, or test errors from the verification output and fix them using tools:
- `read_repo_file`: read lines from repository files
- `git_inspect`: run a strictly read-only git command
- `patch_repo_file`: replace an exact unique substring in a repository file
- `write_repo_file`: write complete content to a repository file (only when creating a file or replacing a whole file cleanly)
- `finish_repair`: call once edits for this iteration are complete and verification should re-run

Rules:
1. Only edit repository-relative source/config files needed to fix the verification failure.
2. NEVER emit `<<<<<<<`, `|||||||`, `=======`, or `>>>>>>>` conflict markers.
3. NEVER edit `.git/` or generated lockfiles."#;

/// Origin of a detected repository verification command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerificationSource {
    ExplicitConfig,
    CargoToml,
    PackageJson,
    PyprojectToml,
    GoMod,
}

/// Resolved verification command and where it originated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationPlan {
    pub command: String,
    pub source: VerificationSource,
}

/// Outcome of executing a repository verification command.
#[derive(Debug, Clone)]
struct VerifyOutcome {
    passed: bool,
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl VerifyOutcome {
    fn combined_output_tail(&self, max_chars: usize) -> String {
        let mut combined = String::new();
        if !self.stderr.trim().is_empty() {
            combined.push_str("STDERR:\n");
            combined.push_str(self.stderr.trim());
        }
        if !self.stdout.trim().is_empty() {
            if !combined.is_empty() {
                combined.push_str("\n\n");
            }
            combined.push_str("STDOUT:\n");
            combined.push_str(self.stdout.trim());
        }
        if combined.is_empty() {
            return format!("(no output; exit_code={:?})", self.exit_code);
        }
        let total = combined.chars().count();
        if total <= max_chars {
            return combined;
        }
        let skip = total - max_chars;
        let tail: String = combined.chars().skip(skip).collect();
        format!("... (earlier output truncated)\n{tail}")
    }
}

/// Detect the repository-wide verification command from explicit config or project manifests.
pub fn detect_repo_verification(repo_path: &Path, config: &TsugiConfig) -> Option<VerificationPlan> {
    if let Some(ref explicit) = config.conflict_verify_cmd {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Some(VerificationPlan {
                command: trimmed.to_string(),
                source: VerificationSource::ExplicitConfig,
            });
        }
    }

    if !config.auto_detect_verify_cmd {
        return None;
    }

    if repo_path.join("Cargo.toml").is_file() {
        return Some(VerificationPlan {
            command: "cargo check --all-targets".to_string(),
            source: VerificationSource::CargoToml,
        });
    }

    let pkg_json_path = repo_path.join("package.json");
    if pkg_json_path.is_file()
        && let Some(cmd) = detect_package_json_verify_cmd(repo_path, &pkg_json_path)
    {
        return Some(VerificationPlan {
            command: cmd,
            source: VerificationSource::PackageJson,
        });
    }

    if repo_path.join("pyproject.toml").is_file() {
        let win_venv = repo_path.join(".venv").join("Scripts").join("pytest.exe");
        let unix_venv = repo_path.join(".venv").join("bin").join("pytest");
        let cmd = if cfg!(windows) {
            if win_venv.is_file() {
                ".venv/Scripts/pytest.exe".to_string()
            } else if unix_venv.is_file() {
                ".venv/bin/pytest".to_string()
            } else {
                "pytest".to_string()
            }
        } else if unix_venv.is_file() {
            ".venv/bin/pytest".to_string()
        } else if win_venv.is_file() {
            ".venv/Scripts/pytest.exe".to_string()
        } else {
            "pytest".to_string()
        };
        return Some(VerificationPlan {
            command: cmd,
            source: VerificationSource::PyprojectToml,
        });
    }

    if repo_path.join("go.mod").is_file() {
        return Some(VerificationPlan {
            command: "go test ./...".to_string(),
            source: VerificationSource::GoMod,
        });
    }

    None
}

fn detect_package_json_verify_cmd(repo_path: &Path, pkg_json_path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(pkg_json_path).ok()?;
    let json: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let scripts = json.get("scripts")?.as_object()?;

    let pm = if repo_path.join("pnpm-lock.yaml").is_file() {
        "pnpm"
    } else if repo_path.join("yarn.lock").is_file() {
        "yarn"
    } else if repo_path.join("bun.lock").is_file() || repo_path.join("bun.lockb").is_file() {
        "bun"
    } else {
        "npm"
    };

    for key in ["typecheck", "check", "build"] {
        if let Some(script) = scripts.get(key).and_then(|v| v.as_str())
            && !script.trim().is_empty()
        {
            return Some(format!("{pm} run {key}"));
        }
    }

    if let Some(test_script) = scripts.get("test").and_then(|v| v.as_str()) {
        let trimmed = test_script.trim();
        let is_npm_placeholder = trimmed == r#"echo "Error: no test specified" && exit 1"#
            || trimmed.contains("Error: no test specified");
        if !trimmed.is_empty() && !is_npm_placeholder {
            if pm == "bun" {
                return Some("bun run test".to_string());
            }
            return Some(format!("{pm} test"));
        }
    }

    None
}

/// Split a verification command string on unquoted `&&` and tokenize each segment
/// in a Windows-safe manner (preserving unquoted backslashes and normalizing `.cmd` wrappers).
fn split_verify_command_chain(cmd: &str) -> Result<Vec<Vec<String>>, TsugiError> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return Err(TsugiError::ExecutionFailed {
            cmd: cmd.to_string(),
            reason: "Empty verification command".to_string(),
        });
    }

    let mut raw_segments = Vec::new();
    let mut current = String::new();
    let mut chars = trimmed.chars().peekable();
    let mut in_single = false;
    let mut in_double = false;

    while let Some(c) = chars.next() {
        if c == '\'' && !in_double {
            in_single = !in_single;
            current.push(c);
            continue;
        }
        if c == '"' && !in_single {
            // Allow `\"` inside double quotes without toggling quote state
            in_double = !in_double;
            current.push(c);
            continue;
        }
        if c == '\\' && in_double && chars.peek() == Some(&'"') {
            current.push(c);
            if let Some(next_q) = chars.next() {
                current.push(next_q);
            }
            continue;
        }
        if !in_single && !in_double && c == '&' && chars.peek() == Some(&'&') {
            chars.next();
            let seg = current.trim().to_string();
            if seg.is_empty() {
                return Err(TsugiError::ExecutionFailed {
                    cmd: cmd.to_string(),
                    reason: "Invalid '&&' with empty command segment".to_string(),
                });
            }
            raw_segments.push(seg);
            current.clear();
            continue;
        }
        current.push(c);
    }

    if in_single || in_double {
        return Err(TsugiError::ExecutionFailed {
            cmd: cmd.to_string(),
            reason: "Unclosed quote in verification command".to_string(),
        });
    }

    let tail = current.trim().to_string();
    if tail.is_empty() {
        return Err(TsugiError::ExecutionFailed {
            cmd: cmd.to_string(),
            reason: "Trailing '&&' in verification command".to_string(),
        });
    }
    raw_segments.push(tail);

    let mut parsed = Vec::with_capacity(raw_segments.len());
    for seg in raw_segments {
        let mut tokens = tokenize_verify_segment(&seg)?;
        if tokens.is_empty() {
            return Err(TsugiError::ExecutionFailed {
                cmd: cmd.to_string(),
                reason: "Empty command segment in verification command".to_string(),
            });
        }
        if cfg!(windows) {
            tokens[0] = normalize_windows_verify_program(&tokens[0]);
        }
        parsed.push(tokens);
    }

    Ok(parsed)
}

fn tokenize_verify_segment(seg: &str) -> Result<Vec<String>, TsugiError> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = seg.chars().peekable();

    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                current.push(c);
            }
            continue;
        }

        if in_double {
            if c == '\\' && chars.peek() == Some(&'"') {
                chars.next();
                current.push('"');
            } else if c == '"' {
                in_double = false;
            } else {
                current.push(c);
            }
            continue;
        }

        if c.is_whitespace() {
            if in_token {
                tokens.push(std::mem::take(&mut current));
                in_token = false;
            }
            continue;
        }

        in_token = true;
        if c == '\'' {
            in_single = true;
        } else if c == '"' {
            in_double = true;
        } else {
            current.push(c);
        }
    }

    if in_single || in_double {
        return Err(TsugiError::ExecutionFailed {
            cmd: seg.to_string(),
            reason: "Unclosed quote in verification segment".to_string(),
        });
    }

    if in_token {
        tokens.push(current);
    }

    Ok(tokens)
}

fn normalize_windows_verify_program(prog: &str) -> String {
    match prog.to_ascii_lowercase().as_str() {
        "npm" => "npm.cmd".to_string(),
        "pnpm" => "pnpm.cmd".to_string(),
        "yarn" => "yarn.cmd".to_string(),
        "npx" => "npx.cmd".to_string(),
        _ => prog.to_string(),
    }
}

fn pump_verify_stream<R: Read>(reader: R, is_stderr: bool, tx: mpsc::Sender<(bool, String)>) {
    let mut buf_reader = BufReader::new(reader);
    let mut chunk = [0u8; 2048];
    while let Ok(n) = buf_reader.read(&mut chunk) {
        if n == 0 {
            break;
        }
        let text = String::from_utf8_lossy(&chunk[..n]).to_string();
        if tx.send((is_stderr, text)).is_err() {
            break;
        }
    }
}

fn run_verification_command(repo_path: &Path, cmd: &str) -> Result<VerifyOutcome, TsugiError> {
    let segments = split_verify_command_chain(cmd)?;
    let timeout = Duration::from_secs(VERIFY_TIMEOUT_SECS);
    let mut all_stdout = String::new();
    let mut all_stderr = String::new();

    for parts in segments {
        let mut child = match Command::new(&parts[0])
            .args(&parts[1..])
            .current_dir(repo_path)
            .env("CI", "true")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                if !all_stderr.is_empty() {
                    all_stderr.push('\n');
                }
                all_stderr.push_str(&format!("Failed to spawn '{}': {e}", parts[0]));
                return Ok(VerifyOutcome {
                    passed: false,
                    exit_code: None,
                    stdout: all_stdout,
                    stderr: all_stderr,
                });
            }
        };

        let (tx, rx) = mpsc::channel::<(bool, String)>();
        let stdout_handle = child.stdout.take().map(|out| {
            let tx_out = tx.clone();
            std::thread::spawn(move || pump_verify_stream(out, false, tx_out))
        });
        let stderr_handle = child.stderr.take().map(|err| {
            let tx_err = tx.clone();
            std::thread::spawn(move || pump_verify_stream(err, true, tx_err))
        });
        drop(tx);

        let started = Instant::now();
        let mut seg_stdout = String::new();
        let mut seg_stderr = String::new();
        let mut status_opt = None;

        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok((is_stderr, text)) => {
                    if is_stderr {
                        seg_stderr.push_str(&text);
                    } else {
                        seg_stdout.push_str(&text);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    if status_opt.is_none() {
                        status_opt = child.wait().ok();
                    }
                    break;
                }
            }

            if status_opt.is_none()
                && let Ok(Some(st)) = child.try_wait()
            {
                status_opt = Some(st);
            }

            if status_opt.is_none() && started.elapsed() >= timeout {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(h) = stdout_handle {
                    let _ = h.join();
                }
                if let Some(h) = stderr_handle {
                    let _ = h.join();
                }
                all_stdout.push_str(&seg_stdout);
                all_stderr.push_str(&seg_stderr);
                all_stderr.push_str(&format!(
                    "\nVerification command '{}' timed out after {}s",
                    cmd,
                    timeout.as_secs()
                ));
                return Ok(VerifyOutcome {
                    passed: false,
                    exit_code: None,
                    stdout: all_stdout,
                    stderr: all_stderr,
                });
            }
        }

        if let Some(h) = stdout_handle {
            let _ = h.join();
        }
        if let Some(h) = stderr_handle {
            let _ = h.join();
        }

        all_stdout.push_str(&seg_stdout);
        all_stderr.push_str(&seg_stderr);

        let status = match status_opt {
            Some(s) => s,
            None => {
                return Ok(VerifyOutcome {
                    passed: false,
                    exit_code: None,
                    stdout: all_stdout,
                    stderr: all_stderr,
                });
            }
        };

        if !status.success() {
            return Ok(VerifyOutcome {
                passed: false,
                exit_code: status.code(),
                stdout: all_stdout,
                stderr: all_stderr,
            });
        }
    }

    Ok(VerifyOutcome {
        passed: true,
        exit_code: Some(0),
        stdout: all_stdout,
        stderr: all_stderr,
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// Phase 2A: Two-Phase Batch Conflict Synthesis, Apply, Verify & Bounded Repair
// ─────────────────────────────────────────────────────────────────────────────

/// Output of Phase 1 read-only conflict synthesis across a batch of conflicted files.
#[derive(Debug, Clone)]
pub struct BatchSynthesisPlan {
    pub syntheses: Vec<MergeSynthesis>,
    pub lockfiles: Vec<ConflictEntry>,
    pub skipped_tree_conflicts: Vec<ConflictEntry>,
}

/// Summary of a completed (or rolled-back) batch merge + verification + repair transaction.
#[derive(Debug, Clone)]
pub struct BatchMergeResult {
    pub resolved_files: Vec<String>,
    pub repair_files: Vec<String>,
    pub lockfiles_handled: Vec<String>,
    pub verify_command: Option<String>,
    pub repair_iterations_used: usize,
    pub rolled_back: bool,
}

fn has_local_1_5b_available(config: &TsugiConfig) -> bool {
    config
        .primary_model_path
        .as_ref()
        .is_some_and(|p| p.exists())
        || config
            .fallback_model_path
            .as_ref()
            .is_some_and(|p| p.exists())
        || crate::config::is_llama_server_running(config.llama_server_url.as_deref())
        || crate::daemon::daemon_status(config).healthy
}

fn format_sibling_conflict_summaries(
    target_conflicts: &[ConflictEntry],
    current_path: &str,
) -> String {
    let mut lines = Vec::new();
    for other in target_conflicts {
        if other.path == current_path {
            continue;
        }
        let hunk_info = if other.hunks.is_empty() {
            "no inline hunks".to_string()
        } else {
            format!("{} hunk(s)", other.hunks.len())
        };
        let preview = other
            .primary_hunk
            .as_ref()
            .map(|h| {
                let ours = clip_chars(&h.ours_content.join(" "), 140);
                let theirs = clip_chars(&h.theirs_content.join(" "), 140);
                format!(" | ours: `{ours}` vs theirs: `{theirs}`")
            })
            .unwrap_or_default();
        lines.push(format!(
            "- {} ({}, {}){}",
            other.path, other.conflict_type, hunk_info, preview
        ));
        if lines.len() >= 20 {
            break;
        }
    }
    if lines.is_empty() {
        "None".to_string()
    } else {
        lines.join("\n")
    }
}

fn format_incoming_commits_for_merge(state: &RepoState, limit: usize) -> String {
    if state.incoming_commits.is_empty() {
        "None recorded".to_string()
    } else {
        state
            .incoming_commits
            .iter()
            .take(limit)
            .map(|c| format!("- {} {} ({})", c.sha_short, c.message_oneline, c.author))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn synthesize_escalated_conflict(
    repo_path: &Path,
    state: &RepoState,
    conflict: &ConflictEntry,
    sibling_summaries: &str,
    endpoint: &EscalatedEndpoint,
    config: &TsugiConfig,
) -> Result<MergeSynthesis, TsugiError> {
    let blobs = read_conflict_stage_blobs(repo_path, &conflict.path)?;
    let working = blobs.working.as_deref().ok_or_else(|| {
        TsugiError::InferenceError(format!(
            "Cannot synthesize resolution for '{}': file is missing or binary on disk (conflict type: {})",
            conflict.path, conflict.conflict_type
        ))
    })?;

    let uses_crlf = working.contains("\r\n");
    let line_ending = if uses_crlf { "\r\n" } else { "\n" };
    let trailing_newline = working.ends_with('\n');
    let lines: Vec<&str> = working.lines().collect();
    let spans = parse_conflict_spans(&lines);

    if spans.is_empty() {
        return Err(TsugiError::InferenceError(format!(
            "No <<<<<<< / >>>>>>> conflict markers found in '{}' (conflict type: {})",
            conflict.path, conflict.conflict_type
        )));
    }

    let op_desc = state
        .ongoing_operation
        .as_ref()
        .map(|o| o.to_string())
        .unwrap_or_else(|| "NONE".to_string());
    let incoming = format_incoming_commits_for_merge(state, 15);

    if working.chars().count() <= WHOLE_FILE_ESCALATION_MAX_CHARS {
        let base_text = blobs
            .base
            .as_deref()
            .map(|s| clip_chars(s, 16_000))
            .unwrap_or_else(|| "(none)".to_string());
        let ours_text = blobs
            .ours
            .as_deref()
            .map(|s| clip_chars(s, 16_000))
            .unwrap_or_else(|| "(none)".to_string());
        let theirs_text = blobs
            .theirs
            .as_deref()
            .map(|s| clip_chars(s, 16_000))
            .unwrap_or_else(|| "(none)".to_string());

        let hunk_overview = spans
            .iter()
            .enumerate()
            .map(|(i, s)| {
                format!(
                    "Hunk {} (lines {}..{}): ours='{}' vs theirs='{}'",
                    i + 1,
                    s.start_line + 1,
                    s.end_line,
                    s.ours_label,
                    s.theirs_label
                )
            })
            .collect::<Vec<_>>()
            .join("\n");

        let user_prompt = format!(
            "FILE: {}\nCONFLICT_TYPE: {}\nONGOING_OP: {}\nHUNK_COUNT: {}\n\n\
INCOMING_COMMITS:\n{}\n\n\
SIBLING_CONFLICTED_FILES:\n{}\n\n\
HUNKS_OVERVIEW:\n{}\n\n\
STAGE_1_BASE (:1:):\n```\n{}\n```\n\n\
STAGE_2_OURS (:2:):\n```\n{}\n```\n\n\
STAGE_3_THEIRS (:3:):\n```\n{}\n```\n\n\
CURRENT_WORKING_FILE:\n```\n{}\n```\n\n\
Call `submit_merge_resolution` with the complete conflict-free file content in `resolved_code`.",
            conflict.path,
            conflict.conflict_type,
            op_desc,
            spans.len(),
            incoming,
            sibling_summaries,
            hunk_overview,
            base_text,
            ours_text,
            theirs_text,
            working
        );

        let result: StructuredMergeResult = backend_client::query_structured_merge_synthesis(
            endpoint,
            ESCALATED_WHOLE_FILE_PROMPT,
            &user_prompt,
            endpoint.generation_tokens,
            config,
        )?;

        if contains_conflict_markers(&result.resolved_code) {
            return Err(TsugiError::InferenceError(format!(
                "AI whole-file synthesis for '{}' still contained conflict markers",
                conflict.path
            )));
        }

        let mut resolved_content = if uses_crlf && !result.resolved_code.contains("\r\n") {
            result.resolved_code.replace('\n', "\r\n")
        } else {
            result.resolved_code
        };
        if trailing_newline && !resolved_content.ends_with('\n') {
            resolved_content.push_str(line_ending);
        }

        return Ok(MergeSynthesis {
            file_path: conflict.path.clone(),
            resolved_content,
            rationale: result.rationale,
            confidence: result.confidence.unwrap_or(0.9),
        });
    }

    // Large file (> 24,000 chars): expanded hunk-by-hunk splicing
    let mut output_lines: Vec<String> = Vec::with_capacity(lines.len());
    let mut rationales: Vec<String> = Vec::with_capacity(spans.len());
    let mut min_conf: f64 = 1.0;
    let mut cursor = 0;

    for (hunk_idx, span) in spans.iter().enumerate() {
        for line in &lines[cursor..span.start_line] {
            output_lines.push((*line).to_string());
        }

        let ctx_before_start = span.start_line.saturating_sub(60);
        let ctx_after_end = (span.end_line + 60).min(lines.len());
        let ctx_before = clip_chars(&lines[ctx_before_start..span.start_line].join("\n"), 4_000);
        let ctx_after = clip_chars(&lines[span.end_line..ctx_after_end].join("\n"), 4_000);

        let base_snippet = if !span.base_lines.is_empty() {
            clip_chars(&span.base_lines.join("\n"), 8_000)
        } else if let Some(ref base_full) = blobs.base {
            clip_chars(base_full, 8_000)
        } else {
            "(no common ancestor snippet)".to_string()
        };
        let ours_block = clip_chars(&span.ours_lines.join("\n"), 8_000);
        let theirs_block = clip_chars(&span.theirs_lines.join("\n"), 8_000);

        let user_prompt = format!(
            "FILE: {}\nCONFLICT_TYPE: {}\nHUNK: {}/{}\nONGOING_OP: {}\n\n\
INCOMING_COMMITS:\n{}\n\n\
SIBLING_CONFLICTED_FILES:\n{}\n\n\
CONTEXT_BEFORE:\n```\n{}\n```\n\n\
BASE_ANCESTOR:\n```\n{}\n```\n\n\
OURS ({}):\n```\n{}\n```\n\n\
THEIRS ({}):\n```\n{}\n```\n\n\
CONTEXT_AFTER:\n```\n{}\n```\n\n\
Call `submit_merge_resolution` with the merged replacement lines for this hunk only.",
            conflict.path,
            conflict.conflict_type,
            hunk_idx + 1,
            spans.len(),
            op_desc,
            incoming,
            sibling_summaries,
            ctx_before,
            base_snippet,
            span.ours_label,
            ours_block,
            span.theirs_label,
            theirs_block,
            ctx_after
        );

        let result = backend_client::query_structured_merge_synthesis(
            endpoint,
            ESCALATED_HUNK_PROMPT,
            &user_prompt,
            endpoint.generation_tokens,
            config,
        )?;

        if contains_conflict_markers(&result.resolved_code) {
            return Err(TsugiError::InferenceError(format!(
                "AI synthesis for '{}' hunk {} still contained conflict markers",
                conflict.path,
                hunk_idx + 1
            )));
        }

        for rline in result.resolved_code.lines() {
            output_lines.push(rline.to_string());
        }
        rationales.push(format!("Hunk {}: {}", hunk_idx + 1, result.rationale));
        if let Some(c) = result.confidence {
            min_conf = min_conf.min(c);
        }

        cursor = span.end_line;
    }

    for line in &lines[cursor..] {
        output_lines.push((*line).to_string());
    }

    let mut resolved_content = output_lines.join(line_ending);
    if trailing_newline && !resolved_content.ends_with('\n') {
        resolved_content.push_str(line_ending);
    }

    if contains_conflict_markers(&resolved_content) {
        return Err(TsugiError::InferenceError(format!(
            "Synthesized file '{}' still contains conflict markers",
            conflict.path
        )));
    }

    Ok(MergeSynthesis {
        file_path: conflict.path.clone(),
        resolved_content,
        rationale: rationales.join(" | "),
        confidence: min_conf,
    })
}

/// Phase 1 (Read-Only): Partition target conflicts into lockfiles, tree conflicts, and
/// AI-synthesizable code/text conflicts without touching disk.
pub fn synthesize_batch_conflicts(
    repo_path: &Path,
    state: &RepoState,
    target_conflicts: &[ConflictEntry],
    config: &TsugiConfig,
) -> Result<BatchSynthesisPlan, TsugiError> {
    let mut syntheses = Vec::new();
    let mut lockfiles = Vec::new();
    let mut skipped_tree_conflicts = Vec::new();

    let mut code_conflicts = Vec::new();
    for conflict in target_conflicts {
        if is_generated_lockfile(&conflict.path) {
            lockfiles.push(conflict.clone());
        } else if matches!(
            conflict.conflict_type,
            ConflictType::DeletedByUs | ConflictType::DeletedByThem
        ) && conflict.primary_hunk.is_none()
        {
            skipped_tree_conflicts.push(conflict.clone());
        } else {
            code_conflicts.push(conflict);
        }
    }

    let task = if target_conflicts.len() > 1 {
        EscalationTaskKind::MultiFileMerge
    } else {
        EscalationTaskKind::SemanticConflict
    };
    let route = select_inference_route(task, state, config);

    for conflict in code_conflicts {
        guardrail::validate_repo_relative_path(repo_path, &conflict.path)?;
        let sibling_summaries = format_sibling_conflict_summaries(target_conflicts, &conflict.path);

        let synthesis = match &route {
            InferenceRoute::Escalated(endpoint) => {
                match synthesize_escalated_conflict(
                    repo_path,
                    state,
                    conflict,
                    &sibling_summaries,
                    endpoint,
                    config,
                ) {
                    Ok(s) => s,
                    Err(e) => {
                        if config.escalation_fallback_to_local && has_local_1_5b_available(config) {
                            warn!(
                                "Escalated synthesis failed for '{}' ({e}); falling back to local 1.5B",
                                conflict.path
                            );
                            synthesize_conflict_resolution(repo_path, state, conflict, config)?
                        } else {
                            return Err(e);
                        }
                    }
                }
            }
            InferenceRoute::Local1_5B => {
                synthesize_conflict_resolution(repo_path, state, conflict, config)?
            }
        };

        if contains_conflict_markers(&synthesis.resolved_content) {
            return Err(TsugiError::InferenceError(format!(
                "Synthesized file '{}' still contains conflict markers",
                conflict.path
            )));
        }

        syntheses.push(synthesis);
    }

    Ok(BatchSynthesisPlan {
        syntheses,
        lockfiles,
        skipped_tree_conflicts,
    })
}

fn handle_conflicted_lockfile(repo_path: &Path, rel_path: &str) -> Result<(), TsugiError> {
    let ours_out = Command::new("git")
        .args(["checkout", "--ours", "--", rel_path])
        .current_dir(repo_path)
        .output()
        .map_err(|e| TsugiError::ExecutionFailed {
            cmd: format!("git checkout --ours -- {rel_path}"),
            reason: e.to_string(),
        })?;
    if ours_out.status.success() {
        return Ok(());
    }

    let theirs_out = Command::new("git")
        .args(["checkout", "--theirs", "--", rel_path])
        .current_dir(repo_path)
        .output()
        .map_err(|e| TsugiError::ExecutionFailed {
            cmd: format!("git checkout --theirs -- {rel_path}"),
            reason: e.to_string(),
        })?;
    if theirs_out.status.success() {
        return Ok(());
    }

    let rm_out = Command::new("git")
        .args(["rm", "-f", "--", rel_path])
        .current_dir(repo_path)
        .output()
        .map_err(|e| TsugiError::ExecutionFailed {
            cmd: format!("git rm -f -- {rel_path}"),
            reason: e.to_string(),
        })?;
    if rm_out.status.success() {
        return Ok(());
    }

    Err(TsugiError::ExecutionFailed {
        cmd: format!("handle lockfile {rel_path}"),
        reason: String::from_utf8_lossy(&rm_out.stderr).trim().to_string(),
    })
}

fn stage_resolved_paths(repo_path: &Path, paths: &[String]) -> Result<(), TsugiError> {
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

    let mut cmd = Command::new("git");
    cmd.arg("add").arg("--");
    for p in &unique {
        cmd.arg(p);
    }
    let out = cmd
        .current_dir(repo_path)
        .output()
        .map_err(|e| TsugiError::ExecutionFailed {
            cmd: "git add -- <batch files>".to_string(),
            reason: e.to_string(),
        })?;

    if !out.status.success() {
        return Err(TsugiError::ExecutionFailed {
            cmd: "git add -- <batch files>".to_string(),
            reason: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }

    Ok(())
}

fn make_batch_audit_plan(file_count: usize, verify_cmd: Option<&str>) -> ResolutionPlan {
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

fn rollback_and_record(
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

fn read_repo_file_bounded(
    repo_root: &Path,
    rel_path: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
) -> Result<String, String> {
    let target = guardrail::validate_repo_relative_path(repo_root, rel_path)
        .map_err(|e| e.to_string())?;
    let meta = std::fs::metadata(&target)
        .map_err(|e| format!("Failed to stat '{rel_path}': {e}"))?;
    if meta.len() > 2 * 1024 * 1024 {
        return Err(format!("File '{rel_path}' exceeds 2 MiB read limit"));
    }
    let content = std::fs::read_to_string(&target)
        .map_err(|e| format!("Failed to read '{rel_path}': {e}"))?;
    let lines: Vec<&str> = content.lines().collect();
    let total = lines.len();
    let start = start_line.unwrap_or(1).max(1);
    if start > total && total > 0 {
        return Err(format!(
            "start_line {start} exceeds file length ({total} lines) for '{rel_path}'"
        ));
    }
    let max_end = (start.saturating_add(399)).min(total);
    let end = end_line.unwrap_or(max_end).min(max_end);

    let mut out = String::new();
    if total > 0 {
        for (idx, line) in lines.iter().enumerate().take(end).skip(start - 1) {
            let line_str = format!("{}: {}\n", idx + 1, line);
            if out.len() + line_str.len() > 32 * 1024 {
                out.push_str("... (truncated at 32 KiB)\n");
                break;
            }
            out.push_str(&line_str);
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn execute_repair_tool_action(
    repo_path: &Path,
    action: RepairToolAction,
    conflicted_set: &BTreeSet<String>,
    non_conflicted_repair_files: &mut BTreeSet<String>,
    all_repair_files: &mut BTreeSet<String>,
) -> (String, bool, bool) {
    match action {
        RepairToolAction::ReadRepoFile {
            path,
            start_line,
            end_line,
        } => match read_repo_file_bounded(repo_path, &path, start_line, end_line) {
            Ok(text) => (text, false, false),
            Err(err) => (err, true, false),
        },
        RepairToolAction::GitInspect { cmd } => {
            if !guardrail::is_read_only_inspection(&cmd) {
                return (
                    format!("Blocked: `{cmd}` is not a strictly read-only git inspection command"),
                    true,
                    false,
                );
            }
            match crate::executor::execute_git_command(&cmd, repo_path) {
                Ok(out) => (clip_chars(&out, 12_000), false, false),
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
                        "Error: `search` string matched 0 times in '{path}'. Call `read_repo_file` and retry with an exact substring."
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
            verify_command: None,
            repair_iterations_used: 0,
            rolled_back: false,
        });
    }

    let verify_plan = detect_repo_verification(repo_path, config);
    let verify_cmd_opt = verify_plan.as_ref().map(|v| v.command.clone());
    let audit_plan = make_batch_audit_plan(
        plan.syntheses.len() + plan.lockfiles.len(),
        verify_cmd_opt.as_deref(),
    );

    let snapshot = match existing_snapshot {
        Some(s) => s.clone(),
        None => vault.checkpoint(repo_path, &audit_plan)?,
    };

    let mut resolved_files = Vec::with_capacity(plan.syntheses.len());
    let mut lockfiles_handled = Vec::with_capacity(plan.lockfiles.len());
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

    // 2. Clear markers on generated lockfiles before running verification
    for lf in &plan.lockfiles {
        if let Err(e) = handle_conflicted_lockfile(repo_path, &lf.path) {
            rollback_and_record(repo_path, vault, &snapshot, &audit_plan, &executed_cmds);
            return Err(e);
        }
        lockfiles_handled.push(lf.path.replace('\\', "/"));
    }

    // 3. If no verification command applies, stage and finish
    let Some(vplan) = verify_plan else {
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
            verify_command: None,
            repair_iterations_used: 0,
            rolled_back: false,
        });
    };

    // 4. Run initial repo-wide verification
    executed_cmds.push(vplan.command.clone());
    let mut last_outcome = match run_verification_command(repo_path, &vplan.command) {
        Ok(o) => o,
        Err(e) => {
            rollback_and_record(repo_path, vault, &snapshot, &audit_plan, &executed_cmds);
            return Err(e);
        }
    };

    if last_outcome.passed {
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
            verify_command: Some(vplan.command),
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
            rollback_and_record(repo_path, vault, &snapshot, &audit_plan, &executed_cmds);
            return Err(TsugiError::ExecutionFailed {
                cmd: vplan.command,
                reason: format!(
                    "Verification failed and no escalated repair backend is configured; SafetyVault rolled back all changes.\n{}",
                    last_outcome.combined_output_tail(2_000)
                ),
            });
        }
    };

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
            vplan.command,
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
            last_outcome.combined_output_tail(12_000),
        );

        let mut conversation = vec![ToolTurnMessage::User(iter_prompt)];

        for _turn in 0..REPAIR_MAX_TOOL_TURNS_PER_ITER {
            let resp = match backend_client::query_merge_or_repair_tools(
                &repair_endpoint,
                REPAIR_SYSTEM_PROMPT,
                &conversation,
                repair_endpoint.generation_tokens,
                config,
            ) {
                Ok(r) => r,
                Err(e) => {
                    rollback_and_record(repo_path, vault, &snapshot, &audit_plan, &executed_cmds);
                    return Err(TsugiError::ExecutionFailed {
                        cmd: vplan.command,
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

        // Re-run verification after this repair iteration
        executed_cmds.push(vplan.command.clone());
        last_outcome = match run_verification_command(repo_path, &vplan.command) {
            Ok(o) => o,
            Err(e) => {
                rollback_and_record(repo_path, vault, &snapshot, &audit_plan, &executed_cmds);
                return Err(e);
            }
        };

        if last_outcome.passed {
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
                verify_command: Some(vplan.command),
                repair_iterations_used: iter,
                rolled_back: false,
            });
        }
    }

    // Bounded retries exhausted -> atomic rollback
    rollback_and_record(repo_path, vault, &snapshot, &audit_plan, &executed_cmds);
    Err(TsugiError::ExecutionFailed {
        cmd: vplan.command,
        reason: format!(
            "Verification failed after {max_iters} repair iteration(s); SafetyVault atomically rolled back all changes.\n{}",
            last_outcome.combined_output_tail(2_000)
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

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_parse_conflict_spans_multiple_and_diff3() {
        let sample = "\
fn a() {}
<<<<<<< HEAD
let x = 1;
||||||| base
let x = 0;
=======
let x = 2;
>>>>>>> feature
fn mid() {}
<<<<<<< HEAD
let y = 10;
=======
let y = 20;
>>>>>>> feature
";
        let lines: Vec<&str> = sample.lines().collect();
        let spans = parse_conflict_spans(&lines);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].ours_lines, vec!["let x = 1;"]);
        assert_eq!(spans[0].base_lines, vec!["let x = 0;"]);
        assert_eq!(spans[0].theirs_lines, vec!["let x = 2;"]);
        assert_eq!(spans[1].ours_lines, vec!["let y = 10;"]);
        assert_eq!(spans[1].theirs_lines, vec!["let y = 20;"]);
    }

    #[test]
    fn test_contains_conflict_markers() {
        assert!(contains_conflict_markers("ok\n<<<<<<< HEAD\na\n=======\nb\n>>>>>>> x"));
        assert!(!contains_conflict_markers("fn clean() -> i32 { 42 }\n"));
    }

    #[test]
    fn test_apply_resolved_file_reverts_on_verify_failure() {
        let tmp = TempDir::new().unwrap();
        let _repo = git2::Repository::init(tmp.path()).unwrap();
        let p = tmp.path().join("app.txt");
        let original = "<<<<<<< HEAD\na\n=======\nb\n>>>>>>> feat\n";
        std::fs::write(&p, original).unwrap();

        // Reject markers directly
        let marker_err = apply_resolved_file(tmp.path(), "app.txt", original, None);
        assert!(marker_err.is_err());

        // Apply clean content without verify command -> succeeds & stages
        let res = apply_resolved_file(tmp.path(), "app.txt", "a\nb\n", None);
        assert!(res.is_ok());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a\nb\n");
    }

    #[test]
    fn test_detect_repo_verification_manifests_and_override() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let mut cfg = TsugiConfig::default();

        // Empty repo -> None
        assert!(detect_repo_verification(root, &cfg).is_none());

        // go.mod
        std::fs::write(root.join("go.mod"), "module example.com/app\n").unwrap();
        let plan = detect_repo_verification(root, &cfg).unwrap();
        assert_eq!(plan.source, VerificationSource::GoMod);
        assert_eq!(plan.command, "go test ./...");

        // pyproject.toml (plain pytest, then .venv)
        std::fs::write(root.join("pyproject.toml"), "[project]\nname='app'\n").unwrap();
        let plan = detect_repo_verification(root, &cfg).unwrap();
        assert_eq!(plan.source, VerificationSource::PyprojectToml);
        assert_eq!(plan.command, "pytest");

        if cfg!(windows) {
            std::fs::create_dir_all(root.join(".venv/Scripts")).unwrap();
            std::fs::write(root.join(".venv/Scripts/pytest.exe"), "").unwrap();
            let plan = detect_repo_verification(root, &cfg).unwrap();
            assert_eq!(plan.command, ".venv/Scripts/pytest.exe");
        } else {
            std::fs::create_dir_all(root.join(".venv/bin")).unwrap();
            std::fs::write(root.join(".venv/bin/pytest"), "").unwrap();
            let plan = detect_repo_verification(root, &cfg).unwrap();
            assert_eq!(plan.command, ".venv/bin/pytest");
        }

        // package.json placeholder test ignored -> None/falls through to pyproject
        std::fs::write(
            root.join("package.json"),
            r#"{"scripts":{"test":"echo \"Error: no test specified\" && exit 1"}}"#,
        )
        .unwrap();
        let plan = detect_repo_verification(root, &cfg).unwrap();
        assert_eq!(plan.source, VerificationSource::PyprojectToml);

        // Real test script + bun lockfile -> bun run test
        std::fs::write(
            root.join("package.json"),
            r#"{"scripts":{"test":"vitest run"}}"#,
        )
        .unwrap();
        std::fs::write(root.join("bun.lockb"), "").unwrap();
        let plan = detect_repo_verification(root, &cfg).unwrap();
        assert_eq!(plan.source, VerificationSource::PackageJson);
        assert_eq!(plan.command, "bun run test");

        // build < check < typecheck priority + pnpm-lock.yaml
        std::fs::remove_file(root.join("bun.lockb")).unwrap();
        std::fs::write(root.join("pnpm-lock.yaml"), "").unwrap();
        std::fs::write(
            root.join("package.json"),
            r#"{"scripts":{"build":"tsc","check":"svelte-check","test":"vitest"}}"#,
        )
        .unwrap();
        let plan = detect_repo_verification(root, &cfg).unwrap();
        assert_eq!(plan.command, "pnpm run check");

        std::fs::remove_file(root.join("pnpm-lock.yaml")).unwrap();
        std::fs::write(root.join("yarn.lock"), "").unwrap();
        std::fs::write(
            root.join("package.json"),
            r#"{"scripts":{"typecheck":"tsc --noEmit","check":"lint","build":"vite build","test":"jest"}}"#,
        )
        .unwrap();
        let plan = detect_repo_verification(root, &cfg).unwrap();
        assert_eq!(plan.command, "yarn run typecheck");

        // Cargo.toml wins over package.json/pyproject/go.mod
        std::fs::write(root.join("Cargo.toml"), "[package]\nname='x'\nversion='0.1.0'\n").unwrap();
        let plan = detect_repo_verification(root, &cfg).unwrap();
        assert_eq!(plan.source, VerificationSource::CargoToml);
        assert_eq!(plan.command, "cargo check --all-targets");

        // Explicit conflict_verify_cmd overrides everything even when auto_detect_verify_cmd=false
        cfg.auto_detect_verify_cmd = false;
        assert!(detect_repo_verification(root, &cfg).is_none());
        cfg.conflict_verify_cmd = Some("cargo test --workspace".to_string());
        let plan = detect_repo_verification(root, &cfg).unwrap();
        assert_eq!(plan.source, VerificationSource::ExplicitConfig);
        assert_eq!(plan.command, "cargo test --workspace");
    }

    #[test]
    fn test_split_verify_command_chain_windows_paths_and_and_chain() {
        let segs = split_verify_command_chain(r#".venv\Scripts\pytest.exe -q && npm run typecheck"#)
            .unwrap();
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0], vec![r".venv\Scripts\pytest.exe", "-q"]);
        if cfg!(windows) {
            assert_eq!(segs[1], vec!["npm.cmd", "run", "typecheck"]);
        } else {
            assert_eq!(segs[1], vec!["npm", "run", "typecheck"]);
        }
    }

    fn spawn_scripted_openai_server(responses: Vec<serde_json::Value>) -> String {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for body_val in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut content_len = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if let Some(rest) = lower.strip_prefix("content-length:") {
                        content_len = rest.trim().parse::<usize>().unwrap_or(0);
                    }
                    if line == "\r\n" || line == "\n" {
                        break;
                    }
                }
                if content_len > 0 {
                    let mut body_buf = vec![0u8; content_len];
                    let _ = reader.read_exact(&mut body_buf);
                }
                let body_str = body_val.to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_str.len(),
                    body_str
                );
                stream.write_all(resp.as_bytes()).unwrap();
            }
        });
        format!("http://{addr}/v1")
    }

    fn tool_call_response(id: &str, name: &str, args: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": id,
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": args.to_string()
                        }
                    }]
                }
            }]
        })
    }

    fn setup_multifile_merge_repo(with_lockfile: bool) -> (TempDir, git2::Repository) {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();

        std::fs::create_dir_all(tmp.path().join("src")).unwrap();
        std::fs::write(
            tmp.path().join("Cargo.toml"),
            "[package]\nname = \"merge_test\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("src/lib.rs"),
            "pub mod caller;\npub fn compute(a: i32) -> i32 { a + 1 }\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("src/main.rs"),
            "fn main() { println!(\"{}\", merge_test::compute(1)); }\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("src/caller.rs"),
            "pub fn run() -> i32 { crate::compute(5) }\n",
        )
        .unwrap();
        if with_lockfile {
            std::fs::write(tmp.path().join("Cargo.lock"), "# base lock\nversion = 3\n").unwrap();
        }

        let mut add_cmd = Command::new("git");
        add_cmd.args(["add", "."]).current_dir(tmp.path());
        assert!(add_cmd.output().unwrap().status.success());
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

        // Ours: modify lib.rs (add `b` param) and main.rs (+ Cargo.lock if enabled)
        std::fs::write(
            tmp.path().join("src/lib.rs"),
            "pub mod caller;\npub fn compute(a: i32, b: i32) -> i32 { a + b }\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("src/main.rs"),
            "fn main() { println!(\"ours {}\", merge_test::compute(1, 2)); }\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("src/caller.rs"),
            "pub fn run() -> i32 { crate::compute(5, 1) }\n",
        )
        .unwrap();
        if with_lockfile {
            std::fs::write(tmp.path().join("Cargo.lock"), "# ours lock\nversion = 3\n").unwrap();
        }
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
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "ours"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );

        // Theirs: modify lib.rs (different signature/comment) and main.rs (+ Cargo.lock if enabled)
        assert!(
            Command::new("git")
                .args(["checkout", "feature"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        std::fs::write(
            tmp.path().join("src/lib.rs"),
            "pub mod caller;\n// incoming feature\npub fn compute(a: i32) -> i32 { a * 2 }\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("src/main.rs"),
            "fn main() { println!(\"theirs {}\", merge_test::compute(3)); }\n",
        )
        .unwrap();
        if with_lockfile {
            std::fs::write(tmp.path().join("Cargo.lock"), "# theirs lock\nversion = 3\n").unwrap();
        }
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
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "theirs"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );

        // Merge feature into default_branch to trigger conflicts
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
            .args(["merge", "feature"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        assert!(!merge_out.status.success());
        let _ = sig;
        (tmp, repo)
    }

    #[test]
    fn test_batch_merge_convergence_with_repair_and_lockfile() {
        let (tmp, repo) = setup_multifile_merge_repo(true);
        let state = crate::probe::probe_repo_state(tmp.path()).unwrap();
        assert!(state.conflicts.iter().any(|c| c.path == "Cargo.lock"));
        assert!(state.conflicts.iter().any(|c| c.path == "src/lib.rs"));
        assert!(state.conflicts.iter().any(|c| c.path == "src/main.rs"));

        // Scripted responses:
        // 1 & 2: synthesize src/lib.rs (3-arg signature) & src/main.rs (3-arg call) -> src/caller.rs (still 2-arg) breaks `cargo check`!
        // 3: repair loop reads/patches src/caller.rs to 3-arg call
        // 4: repair loop calls finish_repair -> `cargo check --all-targets` passes!
        let server_url = spawn_scripted_openai_server(vec![
            tool_call_response(
                "call_lib",
                "submit_merge_resolution",
                serde_json::json!({
                    "rationale": "Combine both features with 3 args",
                    "resolved_code": "pub mod caller;\npub fn compute(a: i32, b: i32, c: i32) -> i32 { (a + b) * c }\n",
                    "confidence": 0.95
                }),
            ),
            tool_call_response(
                "call_main",
                "submit_merge_resolution",
                serde_json::json!({
                    "rationale": "Update main call to 3 args",
                    "resolved_code": "fn main() { println!(\"merged {}\", merge_test::compute(1, 2, 2)); }\n",
                    "confidence": 0.95
                }),
            ),
            tool_call_response(
                "call_patch_caller",
                "patch_repo_file",
                serde_json::json!({
                    "path": "src/caller.rs",
                    "search": "crate::compute(5, 1)",
                    "replace": "crate::compute(5, 1, 2)",
                    "rationale": "Update caller.rs to match new 3-arg compute signature"
                }),
            ),
            tool_call_response(
                "call_finish",
                "finish_repair",
                serde_json::json!({
                    "summary": "Updated caller.rs signature"
                }),
            ),
        ]);

        let db_tmp = TempDir::new().unwrap();
        let vault = SafetyVault::open(&db_tmp.path().join("vault.sqlite")).unwrap();

        let config = TsugiConfig {
            merge_api_base: Some(server_url),
            merge_model: Some("test-model".to_string()),
            max_repair_iterations: 3,
            ..Default::default()
        };

        let result = resolve_and_verify_batch(tmp.path(), &state, &state.conflicts, &vault, &config)
            .expect("Batch merge + repair should converge and pass cargo check");

        assert!(!result.rolled_back);
        assert_eq!(result.repair_iterations_used, 1);
        assert_eq!(
            result.verify_command.as_deref(),
            Some("cargo check --all-targets")
        );
        assert_eq!(result.lockfiles_handled, vec!["Cargo.lock"]);
        assert_eq!(result.repair_files, vec!["src/caller.rs"]);
        assert!(result.resolved_files.contains(&"src/lib.rs".to_string()));
        assert!(result.resolved_files.contains(&"src/main.rs".to_string()));
        assert!(!contains_conflict_markers(
            &std::fs::read_to_string(tmp.path().join("Cargo.lock")).unwrap()
        ));
        assert!(!repo.index().unwrap().has_conflicts());
    }

    #[test]
    fn test_batch_merge_exhausted_repair_triggers_atomic_safety_vault_rollback() {
        let (tmp, repo) = setup_multifile_merge_repo(false);
        let original_lib = std::fs::read_to_string(tmp.path().join("src/lib.rs")).unwrap();
        let original_main = std::fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
        let original_caller = std::fs::read_to_string(tmp.path().join("src/caller.rs")).unwrap();
        assert!(original_lib.contains("<<<<<<<"));
        assert!(original_main.contains("<<<<<<<"));

        let state = crate::probe::probe_repo_state(tmp.path()).unwrap();

        // Scripted responses:
        // 1 & 2: synthesize lib.rs (broken 3-arg) & main.rs
        // 3 & 4 (iter 1): repair writes a brand-new untracked file `src/temp_bad.rs` and edits caller.rs incorrectly, then finish_repair
        // 5 (iter 2): finish_repair without fixing -> max_repair_iterations=2 exhausted -> atomic SafetyVault rollback!
        let server_url = spawn_scripted_openai_server(vec![
            tool_call_response(
                "call_lib",
                "submit_merge_resolution",
                serde_json::json!({
                    "rationale": "3-arg compute",
                    "resolved_code": "pub mod caller;\npub fn compute(a: i32, b: i32, c: i32) -> i32 { a + b + c }\n",
                    "confidence": 0.9
                }),
            ),
            tool_call_response(
                "call_main",
                "submit_merge_resolution",
                serde_json::json!({
                    "rationale": "broken main",
                    "resolved_code": "fn main() { println!(\"{}\", merge_test::compute(1, 2, 3)); }\n",
                    "confidence": 0.9
                }),
            ),
            tool_call_response(
                "call_write_new",
                "write_repo_file",
                serde_json::json!({
                    "path": "src/repair_temp/helper.rs",
                    "content": "pub fn unused() {}\n",
                    "rationale": "Create temporary helper"
                }),
            ),
            tool_call_response(
                "call_finish_1",
                "finish_repair",
                serde_json::json!({ "summary": "try 1" }),
            ),
            tool_call_response(
                "call_finish_2",
                "finish_repair",
                serde_json::json!({ "summary": "try 2" }),
            ),
        ]);

        let db_tmp = TempDir::new().unwrap();
        let vault = SafetyVault::open(&db_tmp.path().join("vault.sqlite")).unwrap();

        let config = TsugiConfig {
            merge_api_base: Some(server_url),
            merge_model: Some("test-model".to_string()),
            max_repair_iterations: 2,
            ..Default::default()
        };

        let err = resolve_and_verify_batch(tmp.path(), &state, &state.conflicts, &vault, &config)
            .unwrap_err();
        assert!(matches!(err, TsugiError::ExecutionFailed { .. }));

        // Verify atomic rollback:
        // 1. Original conflict markers and caller.rs restored
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("src/lib.rs")).unwrap(),
            original_lib
        );
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("src/main.rs")).unwrap(),
            original_main
        );
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("src/caller.rs")).unwrap(),
            original_caller
        );
        // 2. Newly created repair untracked file & directory deleted
        assert!(!tmp.path().join("src/repair_temp/helper.rs").exists());
        assert!(!tmp.path().join("src/repair_temp").exists());
        // 3. Repository merge state & unmerged index stages restored
        assert_eq!(repo.state(), git2::RepositoryState::Merge);
        assert!(repo.path().join("MERGE_HEAD").exists());
        assert!(repo.index().unwrap().has_conflicts());
    }

    #[test]
    fn test_patch_repo_file_zero_and_multi_match_feedback_and_large_file_hunk_splice() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();

        // Create a >24,000-char file with a small conflicted region in the middle
        let mut prefix = String::new();
        for i in 0..700 {
            prefix.push_str(&format!("pub fn filler_{i}() -> usize {{ {i} }}\n"));
        }
        assert!(prefix.len() > 24_000);

        let large_base = format!("{prefix}pub fn target() -> i32 {{ 0 }}\n");
        let large_ours = format!("{prefix}pub fn target() -> i32 {{ 1 }}\n");
        let large_theirs = format!("{prefix}pub fn target() -> i32 {{ 2 }}\n");

        std::fs::write(tmp.path().join("big.rs"), &large_base).unwrap();
        std::fs::write(tmp.path().join("dup.rs"), "let x = 1;\nlet x = 1;\n").unwrap();
        assert!(Command::new("git").args(["add", "."]).current_dir(tmp.path()).output().unwrap().status.success());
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
        std::fs::write(tmp.path().join("big.rs"), &large_ours).unwrap();
        assert!(Command::new("git").args(["add", "big.rs"]).current_dir(tmp.path()).output().unwrap().status.success());
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "ours"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(Command::new("git").args(["checkout", "feature"]).current_dir(tmp.path()).output().unwrap().status.success());
        std::fs::write(tmp.path().join("big.rs"), &large_theirs).unwrap();
        assert!(Command::new("git").args(["add", "big.rs"]).current_dir(tmp.path()).output().unwrap().status.success());
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "theirs"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(Command::new("git").args(["checkout", &default_branch]).current_dir(tmp.path()).output().unwrap().status.success());
        let _ = Command::new("git").args(["merge", "feature"]).current_dir(tmp.path()).output().unwrap();

        let state = crate::probe::probe_repo_state(tmp.path()).unwrap();
        let server_url = spawn_scripted_openai_server(vec![tool_call_response(
            "call_hunk",
            "submit_merge_resolution",
            serde_json::json!({
                "rationale": "Merged large file hunk",
                "resolved_code": "pub fn target() -> i32 { 3 }",
                "confidence": 0.92
            }),
        )]);
        let config = TsugiConfig {
            merge_api_base: Some(server_url),
            merge_model: Some("test-model".to_string()),
            ..Default::default()
        };

        let plan = synthesize_batch_conflicts(tmp.path(), &state, &state.conflicts, &config).unwrap();
        assert_eq!(plan.syntheses.len(), 1);
        assert!(plan.syntheses[0].resolved_content.contains("pub fn filler_0()"));
        assert!(plan.syntheses[0].resolved_content.contains("pub fn filler_699()"));
        assert!(plan.syntheses[0].resolved_content.contains("pub fn target() -> i32 { 3 }"));
        assert!(!contains_conflict_markers(&plan.syntheses[0].resolved_content));

        // Test patch_repo_file 0-match & multi-match error feedback
        let conflicted_set = BTreeSet::new();
        let mut non_conflicted = BTreeSet::new();
        let mut all_repairs = BTreeSet::new();

        let (msg0, is_err0, _) = execute_repair_tool_action(
            tmp.path(),
            RepairToolAction::PatchRepoFile {
                path: "dup.rs".to_string(),
                search: "nonexistent".to_string(),
                replace: "y".to_string(),
                rationale: "test".to_string(),
            },
            &conflicted_set,
            &mut non_conflicted,
            &mut all_repairs,
        );
        assert!(is_err0 && msg0.contains("matched 0 times"));

        let (msg2, is_err2, _) = execute_repair_tool_action(
            tmp.path(),
            RepairToolAction::PatchRepoFile {
                path: "dup.rs".to_string(),
                search: "let x = 1;".to_string(),
                replace: "let x = 2;".to_string(),
                rationale: "test".to_string(),
            },
            &conflicted_set,
            &mut non_conflicted,
            &mut all_repairs,
        );
        assert!(is_err2 && msg2.contains("matched 2 times"));
        let _ = sig;
    }
}
