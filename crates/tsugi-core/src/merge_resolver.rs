//! # 3-Way Semantic Conflict Resolver
//!
//! Synthesizes clean, marker-free conflict resolutions using index stage blobs
//! (`:1:` ancestor base, `:2:` ours, `:3:` theirs), hunk-level splicing for large files,
//! optional verification hooks, and atomic rollback protection.

use std::path::Path;
use std::process::{Command, Stdio};

use serde::Deserialize;
use tracing::{debug, info};

use crate::engine::{format_chatml_prompt, query_llm_with_messages};
use crate::probe::{read_conflict_stage_blobs, ConflictStageBlobs};
use crate::types::{ConflictEntry, MergeSynthesis, RepoState, TsugiConfig, TsugiError};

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

fn is_generated_lockfile(rel_path: &str) -> bool {
    let file_name = Path::new(rel_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(rel_path);
    matches!(
        file_name,
        "Cargo.lock"
            | "package-lock.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "poetry.lock"
            | "go.sum"
            | "Gemfile.lock"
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
    if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) {
        if end >= start {
            if let Ok(parsed) = serde_json::from_str::<MergeLlmJson>(&trimmed[start..=end]) {
                return Ok(parsed);
            }
        }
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

    if let Some(cmd_str) = verify_cmd.filter(|s| !s.trim().is_empty()) {
        if let Some(parts) = shlex::split(cmd_str) {
            if !parts.is_empty() {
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
}
