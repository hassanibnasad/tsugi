//! # 3-Way Semantic Conflict Resolver
//!
//! Synthesizes clean, marker-free conflict resolutions using index stage blobs
//! (`:1:` ancestor base, `:2:` ours, `:3:` theirs), hunk-level splicing for large files,
//! optional verification hooks, and atomic rollback protection.

use std::collections::{BTreeSet, HashMap, HashSet};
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

#[derive(Debug)]
struct ConflictSpan {
    start_line: usize,
    end_line: usize, // exclusive
    ours_label: String,
    theirs_label: String,
    has_diff3_base: bool,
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
    let mut has_diff3_base = false;
    let mut base_lines = Vec::new();
    let mut ours_lines = Vec::new();
    let mut theirs_lines = Vec::new();

    for (idx, line) in lines.iter().enumerate() {
        if line.starts_with("<<<<<<<") {
            state = State::Ours;
            start_line = idx;
            ours_label = line.trim_start_matches("<<<<<<<").trim().to_string();
            has_diff3_base = false;
            base_lines.clear();
            ours_lines.clear();
            theirs_lines.clear();
            continue;
        }
        match state {
            State::Outside => {}
            State::Ours if line.starts_with("|||||||") => {
                has_diff3_base = true;
                state = State::Base;
            }
            State::Ours | State::Base if line.starts_with("=======") => state = State::Theirs,
            State::Theirs if line.starts_with(">>>>>>>") => {
                let theirs_label = line.trim_start_matches(">>>>>>>").trim().to_string();
                spans.push(ConflictSpan {
                    start_line,
                    end_line: idx + 1,
                    ours_label: std::mem::take(&mut ours_label),
                    theirs_label,
                    has_diff3_base,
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

// ─────────────────────────────────────────────────────────────────────────────
// `:1:` Hunk-Base Extraction (§2)
// ─────────────────────────────────────────────────────────────────────────────

/// Extract the aligned common-ancestor lines for every conflict span in `working_lines`.
///
/// - `diff3` spans (`has_diff3_base == true`) return `Some(span.base_lines)` verbatim (even if empty).
/// - Missing `:1:` (`base_text == None`) returns `None`.
/// - Standard `merge` style aligns `working_lines` context windows around each span against `:1:`
///   with a monotonic `min_cursor` and joint `(b_start, b_end)` scoring across `skip = 0..=4`.
fn extract_all_hunk_bases(
    working_lines: &[&str],
    spans: &[ConflictSpan],
    base_text: Option<&str>,
) -> Vec<Option<Vec<String>>> {
    let base_lines: Option<Vec<&str>> = base_text.map(|b| b.lines().collect());
    let mut results = Vec::with_capacity(spans.len());
    let mut min_cursor: usize = 0;
    let mut prev_aligned = false;

    for (i, span) in spans.iter().enumerate() {
        if span.has_diff3_base {
            results.push(Some(span.base_lines.clone()));
            prev_aligned = false;
            continue;
        }

        let Some(ref b_lines) = base_lines else {
            results.push(None);
            prev_aligned = false;
            continue;
        };

        let m = b_lines.len();
        let prev_end = if i == 0 { 0 } else { spans[i - 1].end_line };
        let next_start = if i + 1 == spans.len() {
            working_lines.len()
        } else {
            spans[i + 1].start_line
        };

        let before_full = &working_lines[prev_end..span.start_line];
        let before_ctx = if before_full.len() > 80 {
            &before_full[before_full.len() - 80..]
        } else {
            before_full
        };

        let after_full = &working_lines[span.end_line..next_start];
        let after_ctx = if after_full.len() > 80 {
            &after_full[..80]
        } else {
            after_full
        };

        // (pos, match_len, skip)
        let mut before_candidates: Vec<(usize, usize, usize)> = Vec::new();
        if span.start_line == 0 || (i > 0 && prev_aligned && prev_end == span.start_line) {
            before_candidates.push((min_cursor, 100, 0));
        }
        if !before_ctx.is_empty() {
            let mut seen: HashSet<(usize, usize)> = HashSet::new();
            for skip in 0..=4 {
                if skip >= before_ctx.len() {
                    break;
                }
                let avail = before_ctx.len() - skip;
                let anchor_end = before_ctx.len() - skip;
                for k in (1..=avail.min(10)).rev() {
                    if min_cursor + k > m {
                        continue;
                    }
                    let needle = &before_ctx[anchor_end - k..anchor_end];
                    for start in min_cursor..=(m - k) {
                        if &b_lines[start..start + k] == needle {
                            let b_start = start + k;
                            if seen.insert((b_start, skip)) {
                                before_candidates.push((b_start, k, skip));
                            }
                        }
                    }
                }
            }
        }

        let mut after_candidates: Vec<(usize, usize, usize)> = Vec::new();
        if span.end_line == working_lines.len() {
            after_candidates.push((m, 100, 0));
        }
        if !after_ctx.is_empty() {
            let mut seen: HashSet<(usize, usize)> = HashSet::new();
            for skip in 0..=4 {
                if skip >= after_ctx.len() {
                    break;
                }
                let avail = after_ctx.len() - skip;
                for k in (1..=avail.min(10)).rev() {
                    if min_cursor + k > m {
                        continue;
                    }
                    let needle = &after_ctx[skip..skip + k];
                    for start in min_cursor..=(m - k) {
                        if &b_lines[start..start + k] == needle {
                            let b_end = start;
                            if seen.insert((b_end, skip)) {
                                after_candidates.push((b_end, k, skip));
                            }
                        }
                    }
                }
            }
        }

        let expected_len = span.ours_lines.len().max(span.theirs_lines.len());
        let expected_pos = (span.start_line.saturating_mul(m)) / working_lines.len().max(1);
        let mut best: Option<(isize, usize, usize, usize, usize)> = None;

        for &(b_start, b_len, b_skip) in &before_candidates {
            for &(b_end, a_len, a_skip) in &after_candidates {
                if b_start < min_cursor || b_start > b_end || b_end > m {
                    continue;
                }
                if b_len == 0 && a_len == 0 {
                    continue;
                }
                let score =
                    ((b_len + a_len) as isize) * 100 - ((b_skip + a_skip) as isize) * 25;
                let distortion = (b_end - b_start).abs_diff(expected_len);
                let pos_diff = b_start.abs_diff(expected_pos);

                let is_better = match best {
                    None => true,
                    Some((best_score, best_dist, best_pos, best_start, _)) => {
                        (score > best_score)
                            || (score == best_score && distortion < best_dist)
                            || (score == best_score
                                && distortion == best_dist
                                && pos_diff < best_pos)
                            || (score == best_score
                                && distortion == best_dist
                                && pos_diff == best_pos
                                && b_start < best_start)
                    }
                };
                if is_better {
                    best = Some((score, distortion, pos_diff, b_start, b_end));
                }
            }
        }

        if let Some((_, _, _, b_start, b_end)) = best {
            min_cursor = b_end;
            prev_aligned = true;
            results.push(Some(
                b_lines[b_start..b_end]
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
            ));
        } else {
            prev_aligned = false;
            results.push(None);
        }
    }

    results
}

fn render_base_snippet(extracted: Option<&[String]>, snippet_limit: usize) -> String {
    match extracted {
        Some([]) => "(empty common ancestor — pure insertion)".to_string(),
        Some(lines) => clip_chars(&lines.join("\n"), snippet_limit),
        None => "(no common ancestor snippet)".to_string(),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Deterministic Whitespace & Import-Order Conflict Resolution (§3.2)
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
struct DeterministicSpanResolution {
    resolved_lines: Vec<String>,
    rationale: String,
}

fn is_indentation_sensitive_file(rel_path: &str) -> bool {
    let file_name = Path::new(rel_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(rel_path)
        .to_ascii_lowercase();
    if file_name == "makefile"
        || file_name.starts_with("makefile.")
        || file_name == "gnumakefile"
    {
        return true;
    }
    let ext = Path::new(rel_path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "py" | "pyi"
            | "yaml"
            | "yml"
            | "mk"
            | "nim"
            | "hs"
            | "jade"
            | "pug"
            | "coffee"
            | "styl"
            | "sass"
    )
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$'
}

fn is_delim_punct(c: char) -> bool {
    matches!(c, '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';')
}

/// Normalize horizontal whitespace within a single line while preserving identifier boundaries.
fn normalize_horizontal_ws(line: &str) -> String {
    let trimmed = line.trim_matches(|c| c == ' ' || c == '\t');
    let mut out = String::with_capacity(trimmed.len());
    let mut pending_ws = false;
    let mut last_char: Option<char> = None;

    for c in trimmed.chars() {
        if c == ' ' || c == '\t' {
            if last_char.is_some() {
                pending_ws = true;
            }
            continue;
        }
        if pending_ws {
            if let Some(prev) = last_char {
                let both_ident = is_ident_char(prev) && is_ident_char(c);
                let both_non_delim_punct = !is_ident_char(prev)
                    && !is_delim_punct(prev)
                    && !is_ident_char(c)
                    && !is_delim_punct(c);
                if both_ident || both_non_delim_punct {
                    out.push(' ');
                }
            }
            pending_ws = false;
        }
        out.push(c);
        last_char = Some(c);
    }

    out
}

fn line_has_string_or_comment_marker(line: &str) -> bool {
    line.contains('\'')
        || line.contains('"')
        || line.contains('`')
        || line.contains("//")
        || line.contains('#')
        || line.contains("/*")
        || line.contains("*/")
        || line.contains("--")
}

fn pick_non_base_side(
    ours: &[String],
    theirs: &[String],
    extracted_base: Option<&[String]>,
) -> Vec<String> {
    if let Some(base) = extracted_base
        && ours == base
        && theirs != base
    {
        return theirs.to_vec();
    }
    ours.to_vec()
}

fn try_resolve_whitespace_span(
    rel_path: &str,
    span: &ConflictSpan,
    extracted_base: Option<&[String]>,
) -> Option<DeterministicSpanResolution> {
    let ours = &span.ours_lines;
    let theirs = &span.theirs_lines;

    // Rule A1: Exact / EOL / trailing-WS / blank-line equivalence (safe for all extensions)
    let ours_a1: Vec<&str> = ours
        .iter()
        .map(|s| s.as_str())
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.trim_end_matches([' ', '\t']))
        .collect();
    let theirs_a1: Vec<&str> = theirs
        .iter()
        .map(|s| s.as_str())
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.trim_end_matches([' ', '\t']))
        .collect();

    if ours_a1 == theirs_a1 {
        let resolved_lines = pick_non_base_side(ours, theirs, extracted_base);
        return Some(DeterministicSpanResolution {
            resolved_lines,
            rationale: "trailing whitespace / blank-line equivalence".to_string(),
        });
    }

    // Rule A2: Indentation / horizontal whitespace equivalence (non-indentation-sensitive only)
    if is_indentation_sensitive_file(rel_path) {
        return None;
    }

    let ours_nb: Vec<&str> = ours
        .iter()
        .map(|s| s.as_str())
        .filter(|l| !l.trim().is_empty())
        .collect();
    let theirs_nb: Vec<&str> = theirs
        .iter()
        .map(|s| s.as_str())
        .filter(|l| !l.trim().is_empty())
        .collect();

    if ours_nb.is_empty() || ours_nb.len() != theirs_nb.len() {
        return None;
    }

    for (&o_line, &t_line) in ours_nb.iter().zip(theirs_nb.iter()) {
        if o_line != t_line
            && (line_has_string_or_comment_marker(o_line)
                || line_has_string_or_comment_marker(t_line))
        {
            return None;
        }
        if normalize_horizontal_ws(o_line) != normalize_horizontal_ws(t_line) {
            return None;
        }
    }

    let resolved_lines = pick_non_base_side(ours, theirs, extracted_base);
    Some(DeterministicSpanResolution {
        resolved_lines,
        rationale: "horizontal whitespace / indentation equivalence".to_string(),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImportLang {
    Rust,
    JsTs,
    Python,
    Go,
    Java,
    Kotlin,
}

#[derive(Debug, Clone)]
struct ParsedImport {
    canonical_key: String,
    bindings: Vec<String>,
    original_line: String,
}

fn detect_import_lang(rel_path: &str) -> Option<ImportLang> {
    let ext = Path::new(rel_path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Some(ImportLang::Rust),
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts" => Some(ImportLang::JsTs),
        "py" | "pyi" => Some(ImportLang::Python),
        "go" => Some(ImportLang::Go),
        "java" => Some(ImportLang::Java),
        "kt" | "kts" => Some(ImportLang::Kotlin),
        _ => None,
    }
}

fn collapse_single_spaces(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_valid_simple_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_' || first == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

fn split_top_level_commas(s: &str) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                if depth == 0 {
                    return None;
                }
                depth -= 1;
            }
            ',' if depth == 0 => {
                parts.push(s[start..idx].trim());
                start = idx + 1;
            }
            _ => {}
        }
    }
    if depth != 0 {
        return None;
    }
    let tail = s[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    Some(parts)
}

fn extract_rust_use_bindings(expr: &str, parent_last: Option<&str>, out: &mut Vec<String>) -> bool {
    let trimmed = expr.trim().trim_start_matches("::").trim();
    if trimmed.is_empty() || trimmed.contains('*') {
        return false;
    }

    if let Some(brace_open) = trimmed.find('{') {
        if !trimmed.ends_with('}') {
            return false;
        }
        let prefix = trimmed[..brace_open].trim().trim_end_matches("::").trim();
        let next_parent = prefix
            .rsplit("::")
            .next()
            .filter(|s| !s.is_empty())
            .or(parent_last);
        let inner = &trimmed[brace_open + 1..trimmed.len() - 1];
        let Some(items) = split_top_level_commas(inner) else {
            return false;
        };
        if items.is_empty() {
            return false;
        }
        for item in items {
            if !extract_rust_use_bindings(item, next_parent, out) {
                return false;
            }
        }
        return true;
    }

    if trimmed.contains('}') {
        return false;
    }

    if let Some((_path, alias)) = trimmed.split_once(" as ") {
        let alias = alias.trim();
        if !is_valid_simple_ident(alias) {
            return false;
        }
        out.push(alias.to_string());
        return true;
    }

    let last = trimmed.rsplit("::").next().unwrap_or("").trim();
    if last == "self" {
        if let Some(parent) = parent_last
            && is_valid_simple_ident(parent)
        {
            out.push(parent.to_string());
            return true;
        }
        return false;
    }

    if !is_valid_simple_ident(last) {
        return false;
    }
    out.push(last.to_string());
    true
}

fn parse_rust_import_line(raw_line: &str) -> Option<ParsedImport> {
    let t = raw_line.trim();
    if t.contains("//") || t.contains("/*") || t.contains("*/") || t.contains('*') {
        return None;
    }
    let body = t.strip_prefix("use ")?.strip_suffix(';')?.trim();
    if body.is_empty() || body.contains(';') {
        return None;
    }
    let mut bindings = Vec::new();
    if !extract_rust_use_bindings(body, None, &mut bindings) || bindings.is_empty() {
        return None;
    }
    Some(ParsedImport {
        canonical_key: collapse_single_spaces(t),
        bindings,
        original_line: raw_line.to_string(),
    })
}

fn parse_js_ts_import_line(raw_line: &str) -> Option<ParsedImport> {
    let t = raw_line.trim();
    if t.contains("//")
        || t.contains("/*")
        || t.contains("*/")
        || t.contains("require(")
        || !t.starts_with("import")
    {
        return None;
    }
    let mut no_semi = t;
    if let Some(stripped) = no_semi.strip_suffix(';') {
        no_semi = stripped.trim_end();
    }
    if no_semi.contains(';') {
        return None;
    }
    let after_import = no_semi.strip_prefix("import")?.trim_start();
    // Exclude bare side-effect imports (`import './foo'`, `import "pkg"`)
    if after_import.starts_with('\'') || after_import.starts_with('"') {
        return None;
    }

    // Must have `from '...'` or `from "..."` at the end
    let quote = if after_import.ends_with('\'') {
        '\''
    } else if after_import.ends_with('"') {
        '"'
    } else {
        return None;
    };
    let without_end_q = &after_import[..after_import.len() - 1];
    let mod_start_q = without_end_q.rfind(quote)?;
    let mod_spec = &without_end_q[mod_start_q + 1..];
    if mod_spec.is_empty() {
        return None;
    }
    let before_mod = without_end_q[..mod_start_q].trim_end();
    let clause = before_mod.strip_suffix("from")?.trim();
    if clause.is_empty() {
        return None;
    }

    // Strip optional `type ` prefix (`import type { Foo } from ...`)
    let clause = clause
        .strip_prefix("type ")
        .map(str::trim_start)
        .unwrap_or(clause);
    if clause.is_empty() {
        return None;
    }

    // Check brace balance in clause
    let open_braces = clause.matches('{').count();
    let close_braces = clause.matches('}').count();
    if open_braces != close_braces || open_braces > 1 {
        return None;
    }

    let mut bindings = Vec::new();
    if let Some(brace_start) = clause.find('{') {
        let brace_end = clause.rfind('}')?;
        if brace_end < brace_start {
            return None;
        }
        let prefix = clause[..brace_start].trim();
        if !prefix.is_empty() {
            let def_name = prefix.strip_suffix(',')?.trim();
            if !is_valid_simple_ident(def_name) {
                return None;
            }
            bindings.push(def_name.to_string());
        }
        let suffix = clause[brace_end + 1..].trim();
        if !suffix.is_empty() {
            return None;
        }
        let inner = &clause[brace_start + 1..brace_end];
        let items = split_top_level_commas(inner)?;
        if items.is_empty() {
            return None;
        }
        for item in items {
            let item = item.strip_prefix("type ").map(str::trim_start).unwrap_or(item);
            if let Some((orig, alias)) = item.split_once(" as ") {
                let orig = orig.trim();
                let alias = alias.trim();
                if !is_valid_simple_ident(orig) || !is_valid_simple_ident(alias) {
                    return None;
                }
                bindings.push(alias.to_string());
            } else {
                if !is_valid_simple_ident(item) {
                    return None;
                }
                bindings.push(item.to_string());
            }
        }
    } else if let Some(ns_rest) = clause.strip_prefix('*') {
        let alias = ns_rest.trim().strip_prefix("as ")?.trim();
        if !is_valid_simple_ident(alias) {
            return None;
        }
        bindings.push(alias.to_string());
    } else {
        if !is_valid_simple_ident(clause) {
            return None;
        }
        bindings.push(clause.to_string());
    }

    if bindings.is_empty() {
        return None;
    }

    Some(ParsedImport {
        canonical_key: collapse_single_spaces(t),
        bindings,
        original_line: raw_line.to_string(),
    })
}

fn is_valid_py_dotted(s: &str, allow_leading_dots: bool) -> bool {
    let trimmed = if allow_leading_dots {
        s.trim_start_matches('.')
    } else {
        s
    };
    if trimmed.is_empty() {
        return allow_leading_dots && !s.is_empty() && s.chars().all(|c| c == '.');
    }
    trimmed.split('.').all(is_valid_simple_ident)
}

fn parse_python_import_line(raw_line: &str) -> Option<ParsedImport> {
    // Top-level imports only (zero leading whitespace)
    if raw_line.starts_with([' ', '\t']) {
        return None;
    }
    let t = raw_line.trim_end();
    if t.contains('#')
        || t.contains('\\')
        || t.contains('(')
        || t.contains(')')
        || t.contains(';')
        || t.contains('*')
    {
        return None;
    }

    let canonical_key = collapse_single_spaces(t);
    if canonical_key.starts_with("from __future__ import ") {
        return None;
    }

    let mut bindings = Vec::new();
    if let Some(rest) = canonical_key.strip_prefix("import ") {
        for part in rest.split(',') {
            let p = part.trim();
            if p.is_empty() {
                return None;
            }
            if let Some((mod_name, alias)) = p.split_once(" as ") {
                let mod_name = mod_name.trim();
                let alias = alias.trim();
                if !is_valid_py_dotted(mod_name, false) || !is_valid_simple_ident(alias) {
                    return None;
                }
                bindings.push(alias.to_string());
            } else {
                if !is_valid_py_dotted(p, false) {
                    return None;
                }
                bindings.push(p.to_string());
            }
        }
    } else {
        let rest = canonical_key.strip_prefix("from ")?;
        let (mod_name, names_str) = rest.split_once(" import ")?;
        let mod_name = mod_name.trim();
        if !is_valid_py_dotted(mod_name, true) {
            return None;
        }
        for part in names_str.split(',') {
            let p = part.trim();
            if p.is_empty() {
                return None;
            }
            if let Some((orig, alias)) = p.split_once(" as ") {
                let orig = orig.trim();
                let alias = alias.trim();
                if !is_valid_simple_ident(orig) || !is_valid_simple_ident(alias) {
                    return None;
                }
                bindings.push(alias.to_string());
            } else {
                if !is_valid_simple_ident(p) {
                    return None;
                }
                bindings.push(p.to_string());
            }
        }
    }

    if bindings.is_empty() {
        return None;
    }

    Some(ParsedImport {
        canonical_key,
        bindings,
        original_line: raw_line.to_string(),
    })
}

fn is_inside_go_import_block(working_lines: &[&str], span_start: usize) -> bool {
    for idx in (0..span_start).rev() {
        let line = working_lines[idx].trim();
        let code = line.split("//").next().unwrap_or("").trim();
        if code.is_empty() {
            continue;
        }
        if code == ")" || code.starts_with(')') {
            return false;
        }
        if code.starts_with("import (") || code == "import(" {
            return true;
        }
        if code.starts_with("const (")
            || code.starts_with("const(")
            || code.starts_with("const ")
            || code.starts_with("var (")
            || code.starts_with("var(")
            || code.starts_with("var ")
            || code.starts_with("type (")
            || code.starts_with("type(")
            || code.starts_with("type ")
            || code.starts_with("func ")
            || code.starts_with("package ")
        {
            return false;
        }
    }
    false
}

fn parse_go_import_spec(spec: &str) -> Option<String> {
    let s = spec.trim();
    if !s.ends_with('"') {
        return None;
    }
    let open_q = s.find('"')?;
    let pkg = &s[open_q + 1..s.len() - 1];
    if pkg.is_empty() || pkg.contains('"') || pkg == "C" {
        return None;
    }
    let alias = s[..open_q].trim();
    if alias.is_empty() {
        let pkg_name = pkg.rsplit('/').next().unwrap_or("").trim();
        if !is_valid_simple_ident(pkg_name) {
            return None;
        }
        return Some(pkg_name.to_string());
    }
    // Exclude blank side-effect (`_ "pkg"`) and dot imports (`. "pkg"`)
    if alias == "_" || alias == "." || !is_valid_simple_ident(alias) {
        return None;
    }
    Some(alias.to_string())
}

fn parse_go_import_line(raw_line: &str, inside_import_block: bool) -> Option<ParsedImport> {
    let t = raw_line.trim();
    if t.contains("//") || t.contains("/*") || t.contains("*/") || t == "(" || t == ")" {
        return None;
    }

    let binding = if let Some(rest) = t.strip_prefix("import ") {
        if raw_line.starts_with([' ', '\t']) {
            return None;
        }
        let rest_trim = rest.trim();
        if rest_trim.starts_with('(') {
            return None;
        }
        parse_go_import_spec(rest_trim)?
    } else if inside_import_block {
        parse_go_import_spec(t)?
    } else {
        return None;
    };

    Some(ParsedImport {
        canonical_key: collapse_single_spaces(t),
        bindings: vec![binding],
        original_line: raw_line.to_string(),
    })
}

fn parse_java_kt_import_line(raw_line: &str, lang: ImportLang) -> Option<ParsedImport> {
    let t = raw_line.trim();
    if t.contains("//") || t.contains("/*") || t.contains("*/") || t.contains('*') {
        return None;
    }
    let after_import = t.strip_prefix("import ")?.trim();
    let without_semi = match lang {
        ImportLang::Java => {
            let s = after_import.strip_suffix(';')?;
            if s.contains(';') {
                return None;
            }
            s.trim()
        }
        ImportLang::Kotlin => {
            let s = after_import.strip_suffix(';').unwrap_or(after_import);
            if s.contains(';') {
                return None;
            }
            s.trim()
        }
        _ => return None,
    };

    let body = if lang == ImportLang::Java {
        without_semi
            .strip_prefix("static ")
            .map(str::trim_start)
            .unwrap_or(without_semi)
    } else {
        without_semi
    };

    let binding = if lang == ImportLang::Kotlin
        && let Some((path_part, alias)) = body.split_once(" as ")
    {
        if !is_valid_py_dotted(path_part.trim(), false) || !is_valid_simple_ident(alias.trim()) {
            return None;
        }
        alias.trim().to_string()
    } else {
        if !is_valid_py_dotted(body, false) {
            return None;
        }
        body.rsplit('.').next()?.trim().to_string()
    };

    Some(ParsedImport {
        canonical_key: collapse_single_spaces(t),
        bindings: vec![binding],
        original_line: raw_line.to_string(),
    })
}

fn parse_import_line(
    raw_line: &str,
    lang: ImportLang,
    go_inside_import_block: bool,
) -> Option<ParsedImport> {
    match lang {
        ImportLang::Rust => parse_rust_import_line(raw_line),
        ImportLang::JsTs => parse_js_ts_import_line(raw_line),
        ImportLang::Python => parse_python_import_line(raw_line),
        ImportLang::Go => parse_go_import_line(raw_line, go_inside_import_block),
        ImportLang::Java | ImportLang::Kotlin => parse_java_kt_import_line(raw_line, lang),
    }
}

fn parse_import_block(
    lines: &[String],
    lang: ImportLang,
    go_inside_import_block: bool,
) -> Option<Vec<ParsedImport>> {
    let mut parsed = Vec::new();
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        parsed.push(parse_import_line(line, lang, go_inside_import_block)?);
    }
    Some(parsed)
}

fn try_resolve_import_order_span(
    rel_path: &str,
    working_lines: &[&str],
    span: &ConflictSpan,
    extracted_base: Option<&[String]>,
) -> Option<DeterministicSpanResolution> {
    let lang = detect_import_lang(rel_path)?;
    let go_inside_import_block = if lang == ImportLang::Go {
        is_inside_go_import_block(working_lines, span.start_line)
    } else {
        false
    };

    let ours_parsed = parse_import_block(&span.ours_lines, lang, go_inside_import_block)?;
    let theirs_parsed = parse_import_block(&span.theirs_lines, lang, go_inside_import_block)?;
    if ours_parsed.is_empty() && theirs_parsed.is_empty() {
        return None;
    }

    let base_parsed = match extracted_base {
        Some(base_lines) => Some(parse_import_block(base_lines, lang, go_inside_import_block)?),
        None => None,
    };

    let mut ours_map: HashMap<String, &ParsedImport> = HashMap::new();
    for item in &ours_parsed {
        ours_map.entry(item.canonical_key.clone()).or_insert(item);
    }
    let mut theirs_map: HashMap<String, &ParsedImport> = HashMap::new();
    for item in &theirs_parsed {
        theirs_map.entry(item.canonical_key.clone()).or_insert(item);
    }

    let ours_keys: HashSet<&str> = ours_parsed.iter().map(|i| i.canonical_key.as_str()).collect();
    let theirs_keys: HashSet<&str> = theirs_parsed.iter().map(|i| i.canonical_key.as_str()).collect();

    let should_keep = |key: &str| -> bool {
        match &base_parsed {
            Some(base_items) => {
                let base_keys: HashSet<&str> =
                    base_items.iter().map(|i| i.canonical_key.as_str()).collect();
                (ours_keys.contains(key) && theirs_keys.contains(key))
                    || (ours_keys.contains(key) && !base_keys.contains(key))
                    || (theirs_keys.contains(key) && !base_keys.contains(key))
            }
            None => ours_keys.contains(key) || theirs_keys.contains(key),
        }
    };

    // Build deduplicated merged list in ours-first order followed by theirs-only additions
    let mut merged: Vec<&ParsedImport> = Vec::new();
    let mut emitted_keys: HashSet<String> = HashSet::new();

    for item in &ours_parsed {
        if should_keep(&item.canonical_key) && emitted_keys.insert(item.canonical_key.clone()) {
            merged.push(item);
        }
    }
    for item in &theirs_parsed {
        if should_keep(&item.canonical_key) && emitted_keys.insert(item.canonical_key.clone()) {
            let preferred = ours_map
                .get(&item.canonical_key)
                .copied()
                .unwrap_or(item);
            merged.push(preferred);
        }
    }

    // Bail out if any two distinct normalized imports bind the same local identifier/alias
    let mut seen_bindings: HashMap<&str, &str> = HashMap::new();
    for item in &merged {
        for b in &item.bindings {
            if let Some(&prev_key) = seen_bindings.get(b.as_str()) {
                if prev_key != item.canonical_key {
                    return None;
                }
            } else {
                seen_bindings.insert(b.as_str(), item.canonical_key.as_str());
            }
        }
    }

    let ours_was_sorted = ours_parsed
        .windows(2)
        .all(|w| w[0].canonical_key <= w[1].canonical_key);
    if ours_was_sorted {
        merged.sort_by(|a, b| a.canonical_key.cmp(&b.canonical_key));
    }

    let resolved_lines: Vec<String> = merged
        .iter()
        .map(|item| item.original_line.clone())
        .collect();

    Some(DeterministicSpanResolution {
        rationale: format!("merged {} import(s) deterministically", resolved_lines.len()),
        resolved_lines,
    })
}

fn try_resolve_span_deterministically(
    rel_path: &str,
    working_lines: &[&str],
    span: &ConflictSpan,
    extracted_base: Option<&[String]>,
) -> Option<DeterministicSpanResolution> {
    if let Some(ws) = try_resolve_whitespace_span(rel_path, span, extracted_base) {
        return Some(ws);
    }
    try_resolve_import_order_span(rel_path, working_lines, span, extracted_base)
}

/// Attempt to resolve an entire conflicted file deterministically (pure whitespace/EOL or
/// pure non-colliding import-order conflicts) without calling any LLM.
///
/// Returns `Ok(None)` cleanly on missing/binary files, files without markers, or any hunk
/// requiring semantic LLM resolution.
pub fn try_resolve_file_deterministically(
    repo_path: &Path,
    conflict: &ConflictEntry,
) -> Result<Option<MergeSynthesis>, TsugiError> {
    if is_generated_lockfile(&conflict.path) {
        return Ok(None);
    }

    let blobs = read_conflict_stage_blobs(repo_path, &conflict.path)?;
    let Some(working) = blobs.working.as_deref() else {
        return Ok(None);
    };

    let uses_crlf = working.contains("\r\n");
    let line_ending = if uses_crlf { "\r\n" } else { "\n" };
    let trailing_newline = working.ends_with('\n');
    let lines: Vec<&str> = working.lines().collect();
    let spans = parse_conflict_spans(&lines);
    if spans.is_empty() {
        return Ok(None);
    }

    let extracted_bases = extract_all_hunk_bases(&lines, &spans, blobs.base.as_deref());
    let mut output_lines: Vec<String> = Vec::with_capacity(lines.len());
    let mut rationales: Vec<String> = Vec::with_capacity(spans.len());
    let mut cursor = 0;

    for (hunk_idx, span) in spans.iter().enumerate() {
        let Some(det) = try_resolve_span_deterministically(
            &conflict.path,
            &lines,
            span,
            extracted_bases[hunk_idx].as_deref(),
        ) else {
            return Ok(None);
        };

        for line in &lines[cursor..span.start_line] {
            output_lines.push((*line).to_string());
        }
        output_lines.extend(det.resolved_lines);
        rationales.push(format!("Hunk {}: {}", hunk_idx + 1, det.rationale));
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
        return Ok(None);
    }

    Ok(Some(MergeSynthesis {
        file_path: conflict.path.clone(),
        resolved_content,
        rationale: format!("Deterministic (no LLM): {}", rationales.join(" | ")),
        confidence: 1.0,
    }))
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

    let budgets = resolve_inference_budgets(&InferenceRoute::Local1_5B, config);
    let extracted_bases = extract_all_hunk_bases(&lines, &spans, blobs.base.as_deref());

    let mut output_lines: Vec<String> = Vec::with_capacity(lines.len());
    let mut rationales: Vec<String> = Vec::with_capacity(spans.len());
    let mut min_conf: f64 = 1.0;
    let mut cursor = 0;

    for (hunk_idx, span) in spans.iter().enumerate() {
        // Copy untouched clean lines before this conflict span
        for line in &lines[cursor..span.start_line] {
            output_lines.push((*line).to_string());
        }

        if let Some(det) = try_resolve_span_deterministically(
            &conflict.path,
            &lines,
            span,
            extracted_bases[hunk_idx].as_deref(),
        ) {
            output_lines.extend(det.resolved_lines);
            rationales.push(format!(
                "Hunk {}: Deterministic (no LLM): {}",
                hunk_idx + 1,
                det.rationale
            ));
            cursor = span.end_line;
            continue;
        }

        let ctx_before_start = span.start_line.saturating_sub(budgets.hunk_context_lines);
        let ctx_after_end = (span.end_line + budgets.hunk_context_lines).min(lines.len());
        let ctx_before = clip_chars(
            &lines[ctx_before_start..span.start_line].join("\n"),
            budgets.hunk_snippet_char_limit,
        );
        let ctx_after = clip_chars(
            &lines[span.end_line..ctx_after_end].join("\n"),
            budgets.hunk_snippet_char_limit,
        );

        let (sys, usr) = build_hunk_prompt(
            state,
            conflict,
            extracted_bases[hunk_idx].as_deref(),
            budgets.hunk_snippet_char_limit,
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
            budgets.merge_generation_tokens,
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
    extracted_base: Option<&[String]>,
    snippet_limit: usize,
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

    let base_snippet = render_base_snippet(extracted_base, snippet_limit);
    let ours_block = clip_chars(&span.ours_lines.join("\n"), snippet_limit);
    let theirs_block = clip_chars(&span.theirs_lines.join("\n"), snippet_limit);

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
const LOCKFILE_REGEN_TIMEOUT_SECS: u64 = 30;
const REPAIR_MAX_FILES: usize = 20;
const REPAIR_MAX_FILE_BYTES: usize = 512 * 1024;
const REPAIR_MAX_TOOL_TURNS_PER_ITER: usize = 8;

const ESCALATED_WHOLE_FILE_PROMPT: &str = r#"You are tsugi, an enterprise-grade 3-way Git merge conflict resolver.
You receive a full conflicted file, 3-way stage blobs (:1: base, :2: ours, :3: theirs), all conflict hunks, incoming commits, and sibling conflicted files.
You also have bounded read-only codebase tools (`read_file`, `search_code`, `git_show_commit`, `list_all_conflicts`) if you need to check callers, imports, or recent commit context.
Synthesize the complete, conflict-marker-free file content so all changes integrate cleanly and compile/pass tests together.

Rules:
1. Call `submit_merge_resolution` with `rationale`, `resolved_code` (the FULL file contents), and `confidence`.
2. NEVER include `<<<<<<<`, `|||||||`, `=======`, or `>>>>>>>` markers in `resolved_code`.
3. Preserve unrelated code in the file accurately; do not omit existing functions or imports."#;

const ESCALATED_HUNK_PROMPT: &str = r#"You are tsugi, an enterprise-grade 3-way Git merge conflict resolver.
You receive a large file's conflicted hunk with expanded surrounding context, 3-way ancestor/ours/theirs windows, incoming commits, and sibling conflicted files.
You also have bounded read-only codebase tools (`read_file`, `search_code`, `git_show_commit`, `list_all_conflicts`) if needed before submitting.
Synthesize the exact merged replacement lines for this conflicted hunk only.

Rules:
1. Call `submit_merge_resolution` with `rationale`, `resolved_code` (the replacement lines for THIS hunk only), and `confidence`.
2. NEVER include `<<<<<<<`, `|||||||`, `=======`, or `>>>>>>>` markers in `resolved_code`.
3. Preserve surrounding indentation and syntax."#;

const REPAIR_SYSTEM_PROMPT: &str = r#"You are tsugi, an autonomous repository verification repair agent.
A batch 3-way merge resolution was applied across conflicted files, and repo-wide verification failed.
Diagnose compiler, typecheck, import, signature, or test errors from the verification output and fix them using tools:
- `read_file` / `read_repo_file`: read lines from repository files
- `search_code`: search repository files for an exact literal substring
- `git_show_commit`: inspect a single commit's metadata and diff
- `list_all_conflicts`: list active repository conflicts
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

/// Outcome of handling a single conflicted generated lockfile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockfileOutcome {
    pub path: String,
    pub regenerated: bool,
    pub command: Option<String>,
    pub note: String,
}

/// Output of Phase 1 read-only conflict synthesis across a batch of conflicted files.
#[derive(Debug, Clone)]
pub struct BatchSynthesisPlan {
    pub syntheses: Vec<MergeSynthesis>,
    pub lockfiles: Vec<ConflictEntry>,
    pub skipped_tree_conflicts: Vec<ConflictEntry>,
    pub deterministic_files: Vec<String>,
}

/// Summary of a completed (or rolled-back) batch merge + verification + repair transaction.
#[derive(Debug, Clone)]
pub struct BatchMergeResult {
    pub resolved_files: Vec<String>,
    pub repair_files: Vec<String>,
    pub lockfiles_handled: Vec<String>,
    pub lockfile_outcomes: Vec<LockfileOutcome>,
    pub deterministic_files: Vec<String>,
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

    let budgets = resolve_inference_budgets(&InferenceRoute::Escalated(endpoint.clone()), config);
    let op_desc = state
        .ongoing_operation
        .as_ref()
        .map(|o| o.to_string())
        .unwrap_or_else(|| "NONE".to_string());
    let incoming = format_incoming_commits_for_merge(state, 15);

    if working.chars().count() <= budgets.whole_file_escalation_max_chars {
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

        let result: StructuredMergeResult =
            backend_client::query_structured_merge_synthesis_with_tools(
                repo_path,
                endpoint,
                ESCALATED_WHOLE_FILE_PROMPT,
                &user_prompt,
                budgets.merge_generation_tokens,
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

    // Large file (> whole_file_escalation_max_chars): expanded hunk-by-hunk splicing
    let extracted_bases = extract_all_hunk_bases(&lines, &spans, blobs.base.as_deref());
    let ctx_char_limit = (budgets.hunk_snippet_char_limit / 2).max(1_200);

    let mut output_lines: Vec<String> = Vec::with_capacity(lines.len());
    let mut rationales: Vec<String> = Vec::with_capacity(spans.len());
    let mut min_conf: f64 = 1.0;
    let mut cursor = 0;

    for (hunk_idx, span) in spans.iter().enumerate() {
        for line in &lines[cursor..span.start_line] {
            output_lines.push((*line).to_string());
        }

        if let Some(det) = try_resolve_span_deterministically(
            &conflict.path,
            &lines,
            span,
            extracted_bases[hunk_idx].as_deref(),
        ) {
            output_lines.extend(det.resolved_lines);
            rationales.push(format!(
                "Hunk {}: Deterministic (no LLM): {}",
                hunk_idx + 1,
                det.rationale
            ));
            cursor = span.end_line;
            continue;
        }

        let ctx_before_start = span.start_line.saturating_sub(budgets.hunk_context_lines);
        let ctx_after_end = (span.end_line + budgets.hunk_context_lines).min(lines.len());
        let ctx_before = clip_chars(
            &lines[ctx_before_start..span.start_line].join("\n"),
            ctx_char_limit,
        );
        let ctx_after = clip_chars(
            &lines[span.end_line..ctx_after_end].join("\n"),
            ctx_char_limit,
        );

        let base_snippet = render_base_snippet(
            extracted_bases[hunk_idx].as_deref(),
            budgets.hunk_snippet_char_limit,
        );
        let ours_block = clip_chars(&span.ours_lines.join("\n"), budgets.hunk_snippet_char_limit);
        let theirs_block = clip_chars(&span.theirs_lines.join("\n"), budgets.hunk_snippet_char_limit);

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

        let result = backend_client::query_structured_merge_synthesis_with_tools(
            repo_path,
            endpoint,
            ESCALATED_HUNK_PROMPT,
            &user_prompt,
            budgets.merge_generation_tokens,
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

/// Phase 1 (Read-Only): Partition target conflicts into lockfiles, tree conflicts, deterministic
/// resolutions, and AI-synthesizable code/text conflicts without touching disk.
pub fn synthesize_batch_conflicts(
    repo_path: &Path,
    state: &RepoState,
    target_conflicts: &[ConflictEntry],
    config: &TsugiConfig,
) -> Result<BatchSynthesisPlan, TsugiError> {
    let mut syntheses = Vec::new();
    let mut lockfiles = Vec::new();
    let mut skipped_tree_conflicts = Vec::new();
    let mut deterministic_files = Vec::new();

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
            guardrail::validate_repo_relative_path(repo_path, &conflict.path)?;
            if let Some(det_synth) = try_resolve_file_deterministically(repo_path, conflict)? {
                deterministic_files.push(conflict.path.replace('\\', "/"));
                syntheses.push(det_synth);
            } else {
                code_conflicts.push(conflict);
            }
        }
    }

    if !code_conflicts.is_empty() {
        let task = if target_conflicts.len() > 1 {
            EscalationTaskKind::MultiFileMerge
        } else {
            EscalationTaskKind::SemanticConflict
        };
        let route = select_inference_route(task, state, config);

        for conflict in code_conflicts {
            let sibling_summaries =
                format_sibling_conflict_summaries(target_conflicts, &conflict.path);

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
                            if config.escalation_fallback_to_local
                                && has_local_1_5b_available(config)
                            {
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
    }

    Ok(BatchSynthesisPlan {
        syntheses,
        lockfiles,
        skipped_tree_conflicts,
        deterministic_files,
    })
}

fn find_cargo_manifest_in_ancestors(lock_dir: &Path, repo_root: &Path) -> bool {
    let canon_root = std::fs::canonicalize(repo_root).ok();
    let mut cur = Some(lock_dir);
    while let Some(dir) = cur {
        if dir.join("Cargo.toml").is_file() {
            return true;
        }
        if let Some(ref cr) = canon_root
            && std::fs::canonicalize(dir).ok().as_ref() == Some(cr)
        {
            break;
        }
        if dir == repo_root {
            break;
        }
        cur = dir.parent();
    }
    false
}

fn normalize_windows_lockfile_candidates(prog: &str) -> Vec<String> {
    if !cfg!(windows) {
        return vec![prog.to_string()];
    }
    match prog.to_ascii_lowercase().as_str() {
        "npm" => vec!["npm.cmd".to_string(), "npm".to_string()],
        "pnpm" => vec!["pnpm.cmd".to_string(), "pnpm".to_string()],
        "yarn" => vec!["yarn.cmd".to_string(), "yarn".to_string()],
        "npx" => vec!["npx.cmd".to_string(), "npx".to_string()],
        "bundle" => vec![
            "bundle.cmd".to_string(),
            "bundle.bat".to_string(),
            "bundle".to_string(),
        ],
        _ => vec![prog.to_string()],
    }
}

fn run_lockfile_regen_command(
    lock_dir: &Path,
    prog: &str,
    args: &[&str],
) -> Result<(), String> {
    let candidates = normalize_windows_lockfile_candidates(prog);
    let mut spawned = None;
    let mut last_err = String::new();

    for cand in candidates {
        match Command::new(&cand)
            .args(args)
            .current_dir(lock_dir)
            .env("CI", "true")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(c) => {
                spawned = Some(c);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                last_err = format!("{cand}: {e}");
                continue;
            }
            Err(e) => {
                return Err(format!("failed to spawn '{cand}': {e}"));
            }
        }
    }

    let mut child = match spawned {
        Some(c) => c,
        None => {
            return Err(if last_err.is_empty() {
                format!("tool '{prog}' not found")
            } else {
                format!("tool '{prog}' not found ({last_err})")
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

    let timeout = Duration::from_secs(LOCKFILE_REGEN_TIMEOUT_SECS);
    let started = Instant::now();
    let mut stderr_buf = String::new();
    let mut status_opt = None;

    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok((true, text)) => {
                if stderr_buf.len() < 4096 {
                    stderr_buf.push_str(&text);
                }
            }
            Ok((false, _)) => {}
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
            return Err(format!("timed out after {LOCKFILE_REGEN_TIMEOUT_SECS}s"));
        }
    }

    if let Some(h) = stdout_handle {
        let _ = h.join();
    }
    if let Some(h) = stderr_handle {
        let _ = h.join();
    }

    match status_opt {
        Some(st) if st.success() => Ok(()),
        Some(st) => {
            let detail = stderr_buf.trim();
            if detail.is_empty() {
                Err(format!("exited with status {:?}", st.code()))
            } else {
                Err(clip_chars(detail, 240))
            }
        }
        None => Err("failed to obtain exit status".to_string()),
    }
}

fn resolve_lockfile_regen_spec(
    file_name_lower: &str,
    lock_dir: &Path,
    repo_path: &Path,
) -> Option<(&'static str, Vec<&'static str>, &'static str)> {
    match file_name_lower {
        "cargo.lock" if find_cargo_manifest_in_ancestors(lock_dir, repo_path) => {
            Some(("cargo", vec!["generate-lockfile"], "cargo generate-lockfile"))
        }
        "package-lock.json" if lock_dir.join("package.json").is_file() => Some((
            "npm",
            vec!["install", "--package-lock-only", "--ignore-scripts"],
            "npm install --package-lock-only --ignore-scripts",
        )),
        "pnpm-lock.yaml" if lock_dir.join("package.json").is_file() => Some((
            "pnpm",
            vec!["install", "--lockfile-only", "--ignore-scripts"],
            "pnpm install --lockfile-only --ignore-scripts",
        )),
        "yarn.lock" if lock_dir.join("package.json").is_file() => Some((
            "yarn",
            vec!["install", "--mode=update-lockfile"],
            "yarn install --mode=update-lockfile",
        )),
        "bun.lock" | "bun.lockb" if lock_dir.join("package.json").is_file() => Some((
            "bun",
            vec!["install", "--lockfile-only", "--ignore-scripts"],
            "bun install --lockfile-only --ignore-scripts",
        )),
        "poetry.lock" if lock_dir.join("pyproject.toml").is_file() => {
            Some(("poetry", vec!["lock"], "poetry lock"))
        }
        "go.sum" if lock_dir.join("go.mod").is_file() => {
            Some(("go", vec!["mod", "tidy"], "go mod tidy"))
        }
        "gemfile.lock" if lock_dir.join("Gemfile").is_file() => {
            Some(("bundle", vec!["lock"], "bundle lock"))
        }
        _ => None,
    }
}

fn handle_conflicted_lockfile(
    repo_path: &Path,
    rel_path: &str,
) -> Result<LockfileOutcome, TsugiError> {
    // Step 0: Validate repository-relative read path before invoking git or package managers
    let validated_path = guardrail::validate_repo_relative_read_path(repo_path, rel_path)?;
    let rel_norm = rel_path.trim().replace('\\', "/");

    // Step 1: Clear conflict markers via checkout --ours (fallback --theirs, fallback git rm -f)
    let mut cleared_by_rm = false;
    let ours_out = Command::new("git")
        .args(["checkout", "--ours", "--", rel_path])
        .current_dir(repo_path)
        .output()
        .map_err(|e| TsugiError::ExecutionFailed {
            cmd: format!("git checkout --ours -- {rel_path}"),
            reason: e.to_string(),
        })?;

    if !ours_out.status.success() {
        let theirs_out = Command::new("git")
            .args(["checkout", "--theirs", "--", rel_path])
            .current_dir(repo_path)
            .output()
            .map_err(|e| TsugiError::ExecutionFailed {
                cmd: format!("git checkout --theirs -- {rel_path}"),
                reason: e.to_string(),
            })?;

        if !theirs_out.status.success() {
            let rm_out = Command::new("git")
                .args(["rm", "-f", "--", rel_path])
                .current_dir(repo_path)
                .output()
                .map_err(|e| TsugiError::ExecutionFailed {
                    cmd: format!("git rm -f -- {rel_path}"),
                    reason: e.to_string(),
                })?;
            if !rm_out.status.success() {
                return Err(TsugiError::ExecutionFailed {
                    cmd: format!("handle lockfile {rel_path}"),
                    reason: String::from_utf8_lossy(&rm_out.stderr).trim().to_string(),
                });
            }
            cleared_by_rm = true;
        }
    }

    if cleared_by_rm || !validated_path.exists() {
        return Ok(LockfileOutcome {
            path: rel_norm,
            regenerated: false,
            command: None,
            note: "cleared lockfile via `git rm -f`".to_string(),
        });
    }

    // Step 2: Snapshot clean marker-free bytes (plus go.mod for go.sum)
    let clean_backup = std::fs::read(&validated_path).map_err(|e| TsugiError::ExecutionFailed {
        cmd: format!("read {rel_path}"),
        reason: e.to_string(),
    })?;

    let file_name_lower = Path::new(&rel_norm)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&rel_norm)
        .to_ascii_lowercase();
    let lock_dir = validated_path.parent().unwrap_or(repo_path);
    let go_mod_path = lock_dir.join("go.mod");
    let go_mod_backup = if file_name_lower == "go.sum" {
        std::fs::read(&go_mod_path).ok()
    } else {
        None
    };

    // Step 3: Run mapped package-manager regeneration command if manifest exists
    let Some((prog, args, cmd_display)) =
        resolve_lockfile_regen_spec(&file_name_lower, lock_dir, repo_path)
    else {
        return Ok(LockfileOutcome {
            path: rel_norm,
            regenerated: false,
            command: None,
            note: "markers cleared (--ours); manifest not found for regeneration".to_string(),
        });
    };

    let regen_res = if file_name_lower == "cargo.lock" {
        match run_lockfile_regen_command(lock_dir, "cargo", &["generate-lockfile", "--offline"]) {
            Ok(()) => Ok(()),
            Err(_) => run_lockfile_regen_command(lock_dir, prog, &args),
        }
    } else {
        run_lockfile_regen_command(lock_dir, prog, &args)
    };

    // Step 4: Guard go.mod against unexpected mutation and verify marker-free lockfile output
    if let Some(ref orig_go_mod) = go_mod_backup {
        let current_go_mod = std::fs::read(&go_mod_path).ok();
        if current_go_mod.as_ref() != Some(orig_go_mod) {
            let _ = std::fs::write(&go_mod_path, orig_go_mod);
        }
    }

    match regen_res {
        Ok(()) if validated_path.is_file() => {
            let new_bytes = std::fs::read(&validated_path).unwrap_or_default();
            let has_markers = if file_name_lower == "bun.lockb" {
                false
            } else {
                contains_conflict_markers(&String::from_utf8_lossy(&new_bytes))
            };
            if !has_markers {
                Ok(LockfileOutcome {
                    path: rel_norm,
                    regenerated: true,
                    command: Some(cmd_display.to_string()),
                    note: format!("regenerated via `{cmd_display}`"),
                })
            } else {
                let _ = std::fs::write(&validated_path, &clean_backup);
                Ok(LockfileOutcome {
                    path: rel_norm,
                    regenerated: false,
                    command: Some(cmd_display.to_string()),
                    note: format!(
                        "markers cleared (--ours); restored backup after `{cmd_display}` left markers"
                    ),
                })
            }
        }
        Ok(()) => {
            let _ = std::fs::write(&validated_path, &clean_backup);
            Ok(LockfileOutcome {
                path: rel_norm,
                regenerated: false,
                command: Some(cmd_display.to_string()),
                note: format!(
                    "markers cleared (--ours); restored backup after `{cmd_display}` removed file"
                ),
            })
        }
        Err(reason) => {
            let _ = std::fs::write(&validated_path, &clean_backup);
            Ok(LockfileOutcome {
                path: rel_norm,
                regenerated: false,
                command: Some(cmd_display.to_string()),
                note: format!(
                    "markers cleared (--ours); `{cmd_display}` fallback ({reason})"
                ),
            })
        }
    }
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
            lockfile_outcomes: Vec::new(),
            deterministic_files: plan.deterministic_files.clone(),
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
            lockfile_outcomes,
            deterministic_files: plan.deterministic_files.clone(),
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
            lockfile_outcomes,
            deterministic_files: plan.deterministic_files.clone(),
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
            let local_budgets = resolve_inference_budgets(&InferenceRoute::Local1_5B, config);
            rollback_and_record(repo_path, vault, &snapshot, &audit_plan, &executed_cmds);
            return Err(TsugiError::ExecutionFailed {
                cmd: vplan.command,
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
                lockfile_outcomes,
                deterministic_files: plan.deterministic_files.clone(),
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
            12_000,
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
            12_000,
        );
        assert!(is_err2 && msg2.contains("matched 2 times"));
        let _ = sig;
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Milestone M3 Unit Tests
    // ─────────────────────────────────────────────────────────────────────────

    #[test]
    fn test_extract_hunk_bases_diff3_and_pure_insertion_and_deletion() {
        // 1. diff3 empty base preserved verbatim (never falls back to :1:)
        let diff3_text = "\
line 1
<<<<<<< HEAD
ours_added
||||||| base
=======
theirs_added
>>>>>>> feat
line 2
";
        let lines: Vec<&str> = diff3_text.lines().collect();
        let spans = parse_conflict_spans(&lines);
        assert!(spans[0].has_diff3_base);
        let bases = extract_all_hunk_bases(&lines, &spans, Some("line 1\nUNRELATED_BASE\nline 2\n"));
        assert_eq!(bases, vec![Some(vec![])]);
        assert_eq!(
            render_base_snippet(bases[0].as_deref(), 1200),
            "(empty common ancestor — pure insertion)"
        );

        // 2. Non-diff3 pure insertion between line 1 and line 2
        let merge_insert = "\
line 1
<<<<<<< HEAD
ours_added
=======
theirs_added
>>>>>>> feat
line 2
";
        let lines2: Vec<&str> = merge_insert.lines().collect();
        let spans2 = parse_conflict_spans(&lines2);
        assert!(!spans2[0].has_diff3_base);
        let bases2 = extract_all_hunk_bases(&lines2, &spans2, Some("line 1\nline 2\n"));
        assert_eq!(bases2, vec![Some(vec![])]);
        assert_eq!(
            render_base_snippet(bases2[0].as_deref(), 1200),
            "(empty common ancestor — pure insertion)"
        );

        // 3. Pure deletion / modification with multi-line ancestor retained
        let merge_del = "\
fn head() {}
<<<<<<< HEAD
// deleted in ours
=======
fn body() { return 2; }
>>>>>>> feat
fn tail() {}
";
        let lines3: Vec<&str> = merge_del.lines().collect();
        let spans3 = parse_conflict_spans(&lines3);
        let base3 = "fn head() {}\nfn old_a() {}\nfn old_b() {}\nfn tail() {}\n";
        let bases3 = extract_all_hunk_bases(&lines3, &spans3, Some(base3));
        assert_eq!(
            bases3,
            vec![Some(vec![
                "fn old_a() {}".to_string(),
                "fn old_b() {}".to_string(),
            ])]
        );

        // 4. Missing :1: returns None
        let bases_none = extract_all_hunk_bases(&lines3, &spans3, None);
        assert_eq!(bases_none, vec![None]);
        assert_eq!(
            render_base_snippet(bases_none[0].as_deref(), 1200),
            "(no common ancestor snippet)"
        );
    }

    #[test]
    fn test_extract_hunk_bases_multihunk_monotonic_and_skip_ranking_and_unalignable() {
        // Multi-hunk with identical repeated wrapper lines at top and bottom
        let working = "\
fn dup() {
<<<<<<< HEAD
let v = 1;
=======
let v = 2;
>>>>>>> feat
}
// middle marker
fn dup() {
<<<<<<< HEAD
let w = 10;
=======
let w = 20;
>>>>>>> feat
}
";
        let base = "\
fn dup() {
let v = 0;
}
// middle marker
fn dup() {
let w = 0;
}
";
        let lines: Vec<&str> = working.lines().collect();
        let spans = parse_conflict_spans(&lines);
        let bases = extract_all_hunk_bases(&lines, &spans, Some(base));
        assert_eq!(
            bases,
            vec![
                Some(vec!["let v = 0;".to_string()]),
                Some(vec!["let w = 0;".to_string()]),
            ]
        );

        // skip = 0..=4 multi-occurrence ranking:
        // At index 2 of :1:, `modified_adjacent` appears spuriously (k=1, skip=0),
        // while the true section [anchor_a, anchor_b, anchor_c] + modified_adjacent is at index 10..14 (k=3, skip=1).
        let working_skip = "\
anchor_a
anchor_b
anchor_c
modified_adjacent
<<<<<<< HEAD
let x = 1;
=======
let x = 2;
>>>>>>> feat
after_1
after_2
";
        let base_skip = "\
noise_0
noise_1
modified_adjacent
noise_3
noise_4
anchor_a
anchor_b
anchor_c
old_adjacent
let x = 0;
after_1
after_2
";
        let lines_s: Vec<&str> = working_skip.lines().collect();
        let spans_s = parse_conflict_spans(&lines_s);
        let bases_s = extract_all_hunk_bases(&lines_s, &spans_s, Some(base_skip));
        assert_eq!(
            bases_s,
            vec![Some(vec![
                "old_adjacent".to_string(),
                "let x = 0;".to_string(),
            ])]
        );

        // Unalignable completely rewritten file -> None (not line 1 of :1:)
        let working_rewritten = "\
brand_new_before_1
brand_new_before_2
<<<<<<< HEAD
let z = 1;
=======
let z = 2;
>>>>>>> feat
brand_new_after_1
brand_new_after_2
";
        let base_old = "completely_different_1\ncompletely_different_2\ncompletely_different_3\n";
        let lines_r: Vec<&str> = working_rewritten.lines().collect();
        let spans_r = parse_conflict_spans(&lines_r);
        let bases_r = extract_all_hunk_bases(&lines_r, &spans_r, Some(base_old));
        assert_eq!(bases_r, vec![None]);

        // Verify build_hunk_prompt uses extracted base and renders all states
        let tmp = TempDir::new().unwrap();
        let _repo = git2::Repository::init(tmp.path()).unwrap();
        let state = crate::probe::probe_repo_state(tmp.path()).unwrap();
        let conflict = ConflictEntry {
            path: "src/lib.rs".to_string(),
            conflict_type: ConflictType::BothModified,
            primary_hunk: None,
            hunks: vec![],
        };
        let (_sys, usr_empty) = build_hunk_prompt(
            &state,
            &conflict,
            Some(&[]),
            1200,
            1,
            1,
            &spans[0],
            "fn dup() {",
            "}",
        );
        assert!(usr_empty.contains("(empty common ancestor — pure insertion)"));
        let (_sys, usr_none) = build_hunk_prompt(
            &state,
            &conflict,
            None,
            1200,
            1,
            1,
            &spans[0],
            "fn dup() {",
            "}",
        );
        assert!(usr_none.contains("(no common ancestor snippet)"));
    }

    #[test]
    fn test_deterministic_whitespace_rules_and_bailouts() {
        // 1. Rule A1: trailing WS + blank lines on Python (safe because leading indent unchanged)
        let py_a1 = "\
<<<<<<< HEAD
def greet(name):   

    return name
||||||| base
def greet(name):
    return name
=======
def greet(name):
    return name\t
>>>>>>> feat
";
        let lines: Vec<&str> = py_a1.lines().collect();
        let spans = parse_conflict_spans(&lines);
        let res = try_resolve_span_deterministically("app.py", &lines, &spans[0], Some(&spans[0].base_lines)).unwrap();
        // ours == base != theirs? Wait: ours has trailing space & blank line, so ours != base, picks ours
        assert_eq!(res.resolved_lines[0], "def greet(name):   ");

        // When ours == base != theirs in A1, picks theirs
        let py_a1_base = "\
<<<<<<< HEAD
def greet(name):
    return name
||||||| base
def greet(name):
    return name
=======
def greet(name):  
    return name
>>>>>>> feat
";
        let lines_b: Vec<&str> = py_a1_base.lines().collect();
        let spans_b = parse_conflict_spans(&lines_b);
        let res_b = try_resolve_span_deterministically("app.py", &lines_b, &spans_b[0], Some(&spans_b[0].base_lines)).unwrap();
        assert_eq!(res_b.resolved_lines, vec!["def greet(name):  ", "    return name"]);

        // 2. Rule A2: indentation/horizontal WS resolved for Rust
        let rs_a2 = "\
<<<<<<< HEAD
    let   x  =  compute( a , b );
=======
\tlet x=compute(a,b);
>>>>>>> feat
";
        let lines_rs: Vec<&str> = rs_a2.lines().collect();
        let spans_rs = parse_conflict_spans(&lines_rs);
        let res_rs = try_resolve_span_deterministically("src/lib.rs", &lines_rs, &spans_rs[0], None).unwrap();
        assert_eq!(res_rs.resolved_lines, vec!["    let   x  =  compute( a , b );"]);

        // 3. Rule A2 token boundary bailout: `let x` vs `letx` NEVER fuses
        let rs_tok = "\
<<<<<<< HEAD
let x = 1;
=======
letx = 1;
>>>>>>> feat
";
        let lines_tok: Vec<&str> = rs_tok.lines().collect();
        let spans_tok = parse_conflict_spans(&lines_tok);
        assert!(try_resolve_span_deterministically("src/lib.rs", &lines_tok, &spans_tok[0], None).is_none());

        // 4. Rule A2 indentation-sensitive format bailouts (.py, .yaml, Makefile)
        let py_indent = "\
<<<<<<< HEAD
    x = 1
=======
        x = 1
>>>>>>> feat
";
        let lines_py: Vec<&str> = py_indent.lines().collect();
        let spans_py = parse_conflict_spans(&lines_py);
        assert!(try_resolve_span_deterministically("mod.py", &lines_py, &spans_py[0], None).is_none());
        assert!(try_resolve_span_deterministically("config.yaml", &lines_py, &spans_py[0], None).is_none());
        assert!(try_resolve_span_deterministically("Makefile", &lines_py, &spans_py[0], None).is_none());

        // 5. Rule A2 string literal and comment bailouts
        let rs_str = "\
<<<<<<< HEAD
let msg = \"hello  world\";
=======
let msg = \"hello world\";
>>>>>>> feat
";
        let lines_str: Vec<&str> = rs_str.lines().collect();
        let spans_str = parse_conflict_spans(&lines_str);
        assert!(try_resolve_span_deterministically("src/lib.rs", &lines_str, &spans_str[0], None).is_none());

        let rs_comment = "\
<<<<<<< HEAD
let x = 1; // a  b
=======
let x = 1; // a b
>>>>>>> feat
";
        let lines_cmt: Vec<&str> = rs_comment.lines().collect();
        let spans_cmt = parse_conflict_spans(&lines_cmt);
        assert!(try_resolve_span_deterministically("src/lib.rs", &lines_cmt, &spans_cmt[0], None).is_none());
    }

    #[test]
    fn test_deterministic_import_order_and_bailouts() {
        // 1. Rust sorted imports + 3-way deletion respect
        let rs_imports = "\
<<<<<<< HEAD
    use crate::alpha;
    use crate::gamma;
=======
    use crate::alpha;
    use crate::beta;
    use crate::delta;
>>>>>>> feat
";
        let base_rs = vec![
            "    use crate::alpha;".to_string(),
            "    use crate::beta;".to_string(), // deleted by ours!
        ];
        let lines_rs: Vec<&str> = rs_imports.lines().collect();
        let spans_rs = parse_conflict_spans(&lines_rs);
        let res_rs = try_resolve_span_deterministically("src/lib.rs", &lines_rs, &spans_rs[0], Some(&base_rs)).unwrap();
        assert_eq!(
            res_rs.resolved_lines,
            vec![
                "    use crate::alpha;",
                "    use crate::delta;",
                "    use crate::gamma;",
            ]
        );

        // 2. JS/TS non-colliding imports
        let ts_imports = "\
<<<<<<< HEAD
import { Alpha } from './alpha';
import { Gamma } from './gamma';
=======
import { Beta } from './beta';
import { Gamma } from './gamma';
>>>>>>> feat
";
        let lines_ts: Vec<&str> = ts_imports.lines().collect();
        let spans_ts = parse_conflict_spans(&lines_ts);
        let res_ts = try_resolve_span_deterministically("src/app.ts", &lines_ts, &spans_ts[0], None).unwrap();
        assert_eq!(
            res_ts.resolved_lines,
            vec![
                "import { Alpha } from './alpha';",
                "import { Beta } from './beta';",
                "import { Gamma } from './gamma';",
            ]
        );

        // 3. Python imports + comma multi-binding collision bailout
        let py_ok = "\
<<<<<<< HEAD
from pkg import alpha
import os
=======
from pkg import beta
import sys
>>>>>>> feat
";
        let lines_py_ok: Vec<&str> = py_ok.lines().collect();
        let spans_py_ok = parse_conflict_spans(&lines_py_ok);
        let res_py = try_resolve_span_deterministically("app.py", &lines_py_ok, &spans_py_ok[0], None).unwrap();
        assert_eq!(
            res_py.resolved_lines,
            vec!["from pkg import alpha", "from pkg import beta", "import os", "import sys"]
        );

        let py_collide = "\
<<<<<<< HEAD
from pkg1 import a, b as shared
=======
from pkg2 import shared
>>>>>>> feat
";
        let lines_py_col: Vec<&str> = py_collide.lines().collect();
        let spans_py_col = parse_conflict_spans(&lines_py_col);
        assert!(try_resolve_span_deterministically("app.py", &lines_py_col, &spans_py_col[0], None).is_none());

        // 4. Go verified `import (` block preserves tab indentation, while non-import block bails out
        let go_ok = "\
package main

import (
\t\"fmt\"
<<<<<<< HEAD
\t\"strings\"
=======
\t\"os\"
>>>>>>> feat
)
";
        let lines_go: Vec<&str> = go_ok.lines().collect();
        let spans_go = parse_conflict_spans(&lines_go);
        let res_go = try_resolve_span_deterministically("main.go", &lines_go, &spans_go[0], None).unwrap();
        assert_eq!(res_go.resolved_lines, vec!["\t\"os\"", "\t\"strings\""]);

        let go_not_import = "\
package main

import (
\t\"fmt\"
)

func f() {
\ts := []string{
<<<<<<< HEAD
\t\t\"a\"
=======
\t\t\"b\"
>>>>>>> feat
\t}
}
";
        let lines_go_bad: Vec<&str> = go_not_import.lines().collect();
        let spans_go_bad = parse_conflict_spans(&lines_go_bad);
        assert!(try_resolve_span_deterministically("main.go", &lines_go_bad, &spans_go_bad[0], None).is_none());

        // 5. Java imports + glob bailout + side-effect bailout + symbol collision bailout
        let java_ok = "\
<<<<<<< HEAD
import java.util.List;
=======
import java.util.Map;
>>>>>>> feat
";
        let lines_java: Vec<&str> = java_ok.lines().collect();
        let spans_java = parse_conflict_spans(&lines_java);
        assert!(try_resolve_span_deterministically("Main.java", &lines_java, &spans_java[0], None).is_some());

        let rs_glob = "\
<<<<<<< HEAD
use crate::prelude::*;
=======
use crate::other::Foo;
>>>>>>> feat
";
        let lines_glob: Vec<&str> = rs_glob.lines().collect();
        let spans_glob = parse_conflict_spans(&lines_glob);
        assert!(try_resolve_span_deterministically("src/lib.rs", &lines_glob, &spans_glob[0], None).is_none());

        let js_side_effect = "\
<<<<<<< HEAD
import './polyfill';
=======
import { Foo } from './foo';
>>>>>>> feat
";
        let lines_se: Vec<&str> = js_side_effect.lines().collect();
        let spans_se = parse_conflict_spans(&lines_se);
        assert!(try_resolve_span_deterministically("src/index.ts", &lines_se, &spans_se[0], None).is_none());

        let rs_collision = "\
<<<<<<< HEAD
use a::Client;
=======
use b::Client;
>>>>>>> feat
";
        let lines_col: Vec<&str> = rs_collision.lines().collect();
        let spans_col = parse_conflict_spans(&lines_col);
        assert!(try_resolve_span_deterministically("src/lib.rs", &lines_col, &spans_col[0], None).is_none());

        // Unsorted ours order preserved with theirs additions appended
        let rs_unsorted = "\
<<<<<<< HEAD
use crate::zeta;
use crate::alpha;
=======
use crate::beta;
use crate::alpha;
>>>>>>> feat
";
        let lines_un: Vec<&str> = rs_unsorted.lines().collect();
        let spans_un = parse_conflict_spans(&lines_un);
        let res_un = try_resolve_span_deterministically("src/lib.rs", &lines_un, &spans_un[0], None).unwrap();
        assert_eq!(
            res_un.resolved_lines,
            vec!["use crate::zeta;", "use crate::alpha;", "use crate::beta;"]
        );
    }

    #[test]
    fn test_lockfile_regeneration_offline_fallback_and_go_mod_guard() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();

        // Base commit with Cargo.toml (unreachable dep so offline regen fails) + Cargo.lock + go.mod + go.sum
        std::fs::write(
            tmp.path().join("Cargo.toml"),
            "[package]\nname = \"lf_test\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nnonexistent_tsugi_dep_xyz = { path = \"missing_dir\" }\n",
        )
        .unwrap();
        std::fs::write(tmp.path().join("Cargo.lock"), "# base lock\nversion = 3\n").unwrap();
        let orig_go_mod = "module example.com/app\n\ngo 1.21\n";
        std::fs::write(tmp.path().join("go.mod"), orig_go_mod).unwrap();
        std::fs::write(tmp.path().join("go.sum"), "example.com/a v1.0.0 h1:base=\n").unwrap();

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

        // Ours lockfiles
        std::fs::write(tmp.path().join("Cargo.lock"), "# ours clean lock\nversion = 3\n").unwrap();
        std::fs::write(tmp.path().join("go.sum"), "example.com/a v1.0.0 h1:ours=\n").unwrap();
        assert!(Command::new("git").args(["add", "."]).current_dir(tmp.path()).output().unwrap().status.success());
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "ours"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );

        // Theirs lockfiles
        assert!(Command::new("git").args(["checkout", "feature"]).current_dir(tmp.path()).output().unwrap().status.success());
        std::fs::write(tmp.path().join("Cargo.lock"), "# theirs clean lock\nversion = 3\n").unwrap();
        std::fs::write(tmp.path().join("go.sum"), "example.com/a v1.0.0 h1:theirs=\n").unwrap();
        assert!(Command::new("git").args(["add", "."]).current_dir(tmp.path()).output().unwrap().status.success());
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

        // Path traversal rejected in handle_conflicted_lockfile
        assert!(matches!(
            handle_conflicted_lockfile(tmp.path(), "../Cargo.lock"),
            Err(TsugiError::PolicyViolation(_))
        ));

        // Cargo.lock fails offline regen (missing path dep) -> gracefully restores clean --ours backup
        let cargo_outcome = handle_conflicted_lockfile(tmp.path(), "Cargo.lock").unwrap();
        assert!(!cargo_outcome.regenerated);
        assert_eq!(cargo_outcome.command.as_deref(), Some("cargo generate-lockfile"));
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("Cargo.lock"))
                .unwrap()
                .replace("\r\n", "\n"),
            "# ours clean lock\nversion = 3\n"
        );

        // go.sum keeps clean --ours backup and never mutates go.mod
        let go_outcome = handle_conflicted_lockfile(tmp.path(), "go.sum").unwrap();
        assert_eq!(go_outcome.path, "go.sum");
        assert!(!contains_conflict_markers(&std::fs::read_to_string(tmp.path().join("go.sum")).unwrap()));
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("go.mod"))
                .unwrap()
                .replace("\r\n", "\n"),
            orig_go_mod
        );
    }

    #[test]
    fn test_batch_synthesis_resolves_deterministic_files_offline_with_zero_llm() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();

        std::fs::create_dir_all(tmp.path().join("src")).unwrap();
        std::fs::write(
            tmp.path().join("src/imports.rs"),
            "use std::fmt;\n\npub fn hi() {}\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("src/ws.rs"),
            "pub fn f() -> i32 {\n    let x = 1;\n    x\n}\n",
        )
        .unwrap();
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

        // Ours
        std::fs::write(
            tmp.path().join("src/imports.rs"),
            "use std::fmt;\nuse std::collections::HashMap;\n\npub fn hi() {}\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("src/ws.rs"),
            "pub fn f() -> i32 {\n    let  x = 1;\n    x\n}\n",
        )
        .unwrap();
        assert!(Command::new("git").args(["add", "."]).current_dir(tmp.path()).output().unwrap().status.success());
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "ours"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );

        // Theirs
        assert!(Command::new("git").args(["checkout", "feature"]).current_dir(tmp.path()).output().unwrap().status.success());
        std::fs::write(
            tmp.path().join("src/imports.rs"),
            "use std::fmt;\nuse std::io;\n\npub fn hi() {}\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("src/ws.rs"),
            "pub fn f() -> i32 {\n\tlet x=1;\n    x\n}\n",
        )
        .unwrap();
        assert!(Command::new("git").args(["add", "."]).current_dir(tmp.path()).output().unwrap().status.success());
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
        // Config with NO local model and NO escalated API endpoint!
        let offline_config = TsugiConfig::default();

        let plan = synthesize_batch_conflicts(tmp.path(), &state, &state.conflicts, &offline_config)
            .expect("Deterministic conflicts must resolve offline with zero LLM calls");

        assert_eq!(plan.syntheses.len(), 2);
        assert_eq!(plan.deterministic_files.len(), 2);
        assert!(plan.deterministic_files.contains(&"src/imports.rs".to_string()));
        assert!(plan.deterministic_files.contains(&"src/ws.rs".to_string()));

        let imp = plan.syntheses.iter().find(|s| s.file_path == "src/imports.rs").unwrap();
        assert_eq!(imp.confidence, 1.0);
        assert!(imp.rationale.contains("Deterministic (no LLM)"));
        assert!(imp.resolved_content.contains("use std::collections::HashMap;"));
        assert!(imp.resolved_content.contains("use std::io;"));
        assert!(!contains_conflict_markers(&imp.resolved_content));

        // Clean non-conflicted file returns Ok(None) from try_resolve_file_deterministically
        let clean_entry = ConflictEntry {
            path: "missing_or_clean.rs".to_string(),
            conflict_type: ConflictType::BothModified,
            primary_hunk: None,
            hunks: vec![],
        };
        assert!(try_resolve_file_deterministically(tmp.path(), &clean_entry).unwrap().is_none());
    }

    #[test]
    fn test_escalated_merge_tools_and_repair_read_tools_and_large_file_hunk_loop() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();

        // Build a >24,000-char file with TWO hunks:
        // Hunk 1 is a pure import-order conflict (resolved deterministically with 0 LLM calls).
        // Hunk 2 is a semantic conflict (resolved by escalated LLM after calling `search_code`!).
        let mut mid_filler = String::new();
        for i in 0..700 {
            mid_filler.push_str(&format!("pub fn filler_{i}() -> usize {{ {i} }}\n"));
        }
        assert!(mid_filler.len() > 24_000);

        let base = format!("use std::fmt;\n\n{mid_filler}pub fn target() -> i32 {{ 0 }}\n");
        let ours = format!(
            "use std::fmt;\nuse std::collections::HashMap;\n\n{mid_filler}pub fn target() -> i32 {{ 1 }}\n"
        );
        let theirs = format!(
            "use std::fmt;\nuse std::io;\n\n{mid_filler}pub fn target() -> i32 {{ 2 }}\n"
        );

        std::fs::write(tmp.path().join("big.rs"), &base).unwrap();
        std::fs::write(tmp.path().join("helper.rs"), "pub const MAGIC_FACTOR: i32 = 42;\n")
            .unwrap();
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

        std::fs::write(tmp.path().join("big.rs"), &ours).unwrap();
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
        std::fs::write(tmp.path().join("big.rs"), &theirs).unwrap();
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
        // Only 2 HTTP responses needed because Hunk 1 (imports) is skipped deterministically!
        // Response 1: search_code("MAGIC_FACTOR")
        // Response 2: submit_merge_resolution for Hunk 2
        let server_url = spawn_scripted_openai_server(vec![
            tool_call_response(
                "call_search",
                "search_code",
                serde_json::json!({ "query": "MAGIC_FACTOR" }),
            ),
            tool_call_response(
                "call_submit",
                "submit_merge_resolution",
                serde_json::json!({
                    "rationale": "Used MAGIC_FACTOR after search_code",
                    "resolved_code": "pub fn target() -> i32 { 42 }",
                    "confidence": 0.96
                }),
            ),
        ]);
        let config = TsugiConfig {
            merge_api_base: Some(server_url),
            merge_model: Some("test-model".to_string()),
            ..Default::default()
        };

        let plan = synthesize_batch_conflicts(tmp.path(), &state, &state.conflicts, &config).unwrap();
        assert_eq!(plan.syntheses.len(), 1);
        let synth = &plan.syntheses[0];
        assert!(synth.resolved_content.contains("use std::collections::HashMap;"));
        assert!(synth.resolved_content.contains("use std::io;"));
        assert!(synth.resolved_content.contains("pub fn target() -> i32 { 42 }"));
        assert!(synth.rationale.contains("Hunk 1: Deterministic (no LLM)"));
        assert!(!contains_conflict_markers(&synth.resolved_content));

        // Verify repair read-only tool actions dispatch cleanly
        let conflicted_set = BTreeSet::new();
        let mut non_conflicted = BTreeSet::new();
        let mut all_repairs = BTreeSet::new();

        let (rf_out, rf_err, rf_fin) = execute_repair_tool_action(
            tmp.path(),
            RepairToolAction::ReadFile {
                path: "helper.rs".to_string(),
                start: Some(1),
                end: Some(5),
            },
            &conflicted_set,
            &mut non_conflicted,
            &mut all_repairs,
            4096,
        );
        assert!(!rf_err && !rf_fin && rf_out.contains("MAGIC_FACTOR"));

        let (sc_out, sc_err, _) = execute_repair_tool_action(
            tmp.path(),
            RepairToolAction::SearchCode {
                query: "MAGIC_FACTOR".to_string(),
                path: None,
            },
            &conflicted_set,
            &mut non_conflicted,
            &mut all_repairs,
            4096,
        );
        assert!(!sc_err && sc_out.contains("helper.rs:1:"));

        let (gs_out, gs_err, _) = execute_repair_tool_action(
            tmp.path(),
            RepairToolAction::GitShowCommit {
                sha: "HEAD".to_string(),
                path: None,
            },
            &conflicted_set,
            &mut non_conflicted,
            &mut all_repairs,
            4096,
        );
        assert!(!gs_err && gs_out.contains("ours"));

        let (lc_out, lc_err, _) = execute_repair_tool_action(
            tmp.path(),
            RepairToolAction::ListAllConflicts,
            &conflicted_set,
            &mut non_conflicted,
            &mut all_repairs,
            4096,
        );
        assert!(!lc_err && lc_out.contains("big.rs"));
    }
}
