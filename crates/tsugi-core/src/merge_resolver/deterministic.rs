#[allow(unused_imports)]
use super::*;
use std::collections::{HashMap, HashSet};


// ─────────────────────────────────────────────────────────────────────────────
// `:1:` Hunk-Base Extraction (§2)
// ─────────────────────────────────────────────────────────────────────────────

/// Extract the aligned common-ancestor lines for every conflict span in `working_lines`.
///
/// - `diff3` spans (`has_diff3_base == true`) return `Some(span.base_lines)` verbatim (even if empty).
/// - Missing `:1:` (`base_text == None`) returns `None`.
/// - Standard `merge` style aligns `working_lines` context windows around each span against `:1:`
///   with a monotonic `min_cursor` and joint `(b_start, b_end)` scoring across `skip = 0..=4`.
pub(super) fn extract_all_hunk_bases(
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

pub(super) fn render_base_snippet(extracted: Option<&[String]>, snippet_limit: usize) -> String {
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
pub(super) struct DeterministicSpanResolution {
    pub(super) resolved_lines: Vec<String>,
    pub(super) rationale: String,
}

pub(super) fn is_indentation_sensitive_file(rel_path: &str) -> bool {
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

pub(super) fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$'
}

pub(super) fn is_delim_punct(c: char) -> bool {
    matches!(c, '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';')
}

/// Normalize horizontal whitespace within a single line while preserving identifier boundaries.
pub(super) fn normalize_horizontal_ws(line: &str) -> String {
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

pub(super) fn line_has_string_or_comment_marker(line: &str) -> bool {
    line.contains('\'')
        || line.contains('"')
        || line.contains('`')
        || line.contains("//")
        || line.contains('#')
        || line.contains("/*")
        || line.contains("*/")
        || line.contains("--")
}

pub(super) fn pick_non_base_side(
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

pub(super) fn try_resolve_whitespace_span(
    rel_path: &str,
    span: &ConflictSpan,
    extracted_base: Option<&[String]>,
) -> Option<DeterministicSpanResolution> {
    let ours = &span.ours_lines;
    let theirs = &span.theirs_lines;

    // Rule A1: Exact / EOL / trailing-WS / blank-line equivalence (safe for all extensions)
    fn normalize_a1(lines: &[String]) -> Vec<&str> {
        lines
            .iter()
            .map(|s| s.as_str())
            .filter(|l| !l.trim().is_empty())
            .map(|l| l.trim_end_matches([' ', '\t']))
            .collect()
    }
    let ours_a1 = normalize_a1(ours);
    let theirs_a1 = normalize_a1(theirs);

    if ours_a1 == theirs_a1 {
        let resolved_lines = pick_non_base_side(ours, theirs, extracted_base);
        return Some(DeterministicSpanResolution {
            resolved_lines,
            rationale: "trailing whitespace / blank-line equivalence".to_string(),
        });
    }

    // Rule A1b: One-sided trailing-whitespace / blank-line no-op relative to common ancestor
    if let Some(base) = extracted_base {
        let base_a1 = normalize_a1(base);
        if theirs_a1 == base_a1 && ours_a1 != base_a1 {
            return Some(DeterministicSpanResolution {
                resolved_lines: ours.to_vec(),
                rationale: "one-sided change (theirs matches base modulo trailing whitespace/blank lines)".to_string(),
            });
        }
        if ours_a1 == base_a1 && theirs_a1 != base_a1 {
            return Some(DeterministicSpanResolution {
                resolved_lines: theirs.to_vec(),
                rationale: "one-sided change (ours matches base modulo trailing whitespace/blank lines)".to_string(),
            });
        }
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
pub(super) enum ImportLang {
    Rust,
    JsTs,
    Python,
    Go,
    Java,
    Kotlin,
}

#[derive(Debug, Clone)]
pub(super) struct ParsedImport {
    canonical_key: String,
    bindings: Vec<String>,
    original_line: String,
}

pub(super) fn detect_import_lang(rel_path: &str) -> Option<ImportLang> {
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

pub(super) fn collapse_single_spaces(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn is_valid_simple_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_' || first == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

pub(super) fn split_top_level_commas(s: &str) -> Option<Vec<&str>> {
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

pub(super) fn extract_rust_use_bindings(expr: &str, parent_last: Option<&str>, out: &mut Vec<String>) -> bool {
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

pub(super) fn parse_rust_import_line(raw_line: &str) -> Option<ParsedImport> {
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

pub(super) fn parse_js_ts_import_line(raw_line: &str) -> Option<ParsedImport> {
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

pub(super) fn is_valid_py_dotted(s: &str, allow_leading_dots: bool) -> bool {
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

pub(super) fn parse_python_import_line(raw_line: &str) -> Option<ParsedImport> {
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

pub(super) fn is_inside_go_import_block(working_lines: &[&str], span_start: usize) -> bool {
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

pub(super) fn parse_go_import_spec(spec: &str) -> Option<String> {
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

pub(super) fn parse_go_import_line(raw_line: &str, inside_import_block: bool) -> Option<ParsedImport> {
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

pub(super) fn parse_java_kt_import_line(raw_line: &str, lang: ImportLang) -> Option<ParsedImport> {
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

pub(super) fn parse_import_line(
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

pub(super) fn parse_import_block(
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

pub(super) fn try_resolve_import_order_span(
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

pub(super) fn try_resolve_span_deterministically(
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
