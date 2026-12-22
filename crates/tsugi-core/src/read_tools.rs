//! Bounded read-only codebase inspection tools for escalated agent, merge synthesis,
//! and verification repair loops.
//!
//! All 4 tools (`read_file`, `search_code`, `git_show_commit`, `list_all_conflicts`)
//! enforce strict path/ref guardrails, file-size and output-size bounds, and timeouts.

use std::collections::HashSet;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::guardrail;
use crate::merge_resolver::is_generated_lockfile;
use crate::probe::probe_repo_state;
use crate::types::ReadOnlyToolCall;

const READ_FILE_MAX_BYTES: u64 = 2 * 1024 * 1024;
const READ_FILE_MAX_LINES: usize = 400;
const READ_FILE_OUTPUT_MAX_BYTES: usize = 32 * 1024;

const SEARCH_QUERY_MAX_CHARS: usize = 256;
const SEARCH_MAX_DEPTH: usize = 64;
const SEARCH_MAX_FILES: usize = 2_000;
const SEARCH_MAX_FILE_BYTES: u64 = 512 * 1024;
const SEARCH_MAX_MATCHES: usize = 50;
const SEARCH_MAX_LINE_CHARS: usize = 240;
const SEARCH_OUTPUT_MAX_BYTES: usize = 16 * 1024;

const GIT_SHOW_TIMEOUT_SECS: u64 = 30;
const GIT_SHOW_MAX_LINES: usize = 400;
const GIT_SHOW_OUTPUT_MAX_BYTES: usize = 16 * 1024;

const CONFLICTS_MAX_ENTRIES: usize = 100;
const CONFLICTS_OUTPUT_MAX_BYTES: usize = 16 * 1024;

const SKIPPED_SEARCH_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".venv",
    "__pycache__",
    "dist",
    "build",
    ".next",
];

/// Execute a [`ReadOnlyToolCall`] against `repo_root`, returning `(output, is_error)` and
/// capping the final output to `max_chars` (preserving UTF-8 char boundaries).
pub fn execute_read_only_tool(
    repo_root: &Path,
    call: &ReadOnlyToolCall,
    max_chars: usize,
) -> (String, bool) {
    let (output, is_error) = match call {
        ReadOnlyToolCall::ReadFile { path, start, end } => {
            execute_read_file(repo_root, path, *start, *end)
        }
        ReadOnlyToolCall::SearchCode { query, path } => {
            execute_search_code(repo_root, query, path.as_deref())
        }
        ReadOnlyToolCall::GitShowCommit { sha, path } => {
            execute_git_show_commit(repo_root, sha, path.as_deref())
        }
        ReadOnlyToolCall::ListAllConflicts => execute_list_all_conflicts(repo_root),
    };

    (cap_chars_utf8(&output, max_chars), is_error)
}

/// Read a bounded line range from a repository-relative file (up to 400 lines / 32 KiB).
pub fn execute_read_file(
    repo_root: &Path,
    path: &str,
    start: Option<usize>,
    end: Option<usize>,
) -> (String, bool) {
    let target = match guardrail::validate_repo_relative_read_path(repo_root, path) {
        Ok(p) => p,
        Err(e) => return (e.to_string(), true),
    };

    let meta = match std::fs::metadata(&target) {
        Ok(m) => m,
        Err(e) => return (format!("Failed to stat '{path}': {e}"), true),
    };

    if !meta.is_file() {
        return (format!("Path '{path}' is not a regular file"), true);
    }

    if meta.len() > READ_FILE_MAX_BYTES {
        return (
            format!(
                "File '{path}' ({} bytes) exceeds 2 MiB read limit",
                meta.len()
            ),
            true,
        );
    }

    let bytes = match std::fs::read(&target) {
        Ok(b) => b,
        Err(e) => return (format!("Failed to read '{path}': {e}"), true),
    };

    if bytes.len() as u64 > READ_FILE_MAX_BYTES {
        return (
            format!(
                "File '{path}' ({} bytes) exceeds 2 MiB read limit",
                bytes.len()
            ),
            true,
        );
    }

    let probe_len = bytes.len().min(8 * 1024);
    if bytes[..probe_len].contains(&0) {
        return (
            format!("File '{path}' appears to be binary (NUL byte detected)"),
            true,
        );
    }

    let content = match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(_) => {
            return (
                format!("File '{path}' is not valid UTF-8 text"),
                true,
            );
        }
    };

    let lines: Vec<&str> = content.lines().collect();
    let total_lines = lines.len();
    let start = start.unwrap_or(1).max(1);

    if let Some(req_end) = end
        && req_end < start
    {
        return (
            format!("Invalid line range for '{path}': end ({req_end}) < start ({start})"),
            true,
        );
    }

    if total_lines == 0 {
        return ("(empty file — 0 lines)".to_string(), false);
    }

    if start > total_lines {
        return (
            format!(
                "start ({start}) exceeds file length ({total_lines} lines) for '{path}'"
            ),
            true,
        );
    }

    let max_end = start
        .saturating_add(READ_FILE_MAX_LINES - 1)
        .min(total_lines);
    let clamped_end = end.unwrap_or(max_end).min(max_end);
    let was_line_capped = end.is_some_and(|e| e > max_end)
        || (end.is_none() && total_lines > max_end);

    let mut out = String::new();
    let mut byte_truncated = false;
    let mut last_emitted = start.saturating_sub(1);

    for (idx, line) in lines
        .iter()
        .enumerate()
        .take(clamped_end)
        .skip(start - 1)
    {
        let line_num = idx + 1;
        let line_str = format!("{line_num}: {line}\n");
        if out.len() + line_str.len() > READ_FILE_OUTPUT_MAX_BYTES {
            if out.is_empty() {
                let prefix = format!("{line_num}: ");
                let avail = READ_FILE_OUTPUT_MAX_BYTES.saturating_sub(prefix.len() + 64);
                let clipped = slice_utf8_bytes(line, avail);
                out.push_str(&prefix);
                out.push_str(clipped);
                out.push('\n');
                last_emitted = line_num;
            }
            byte_truncated = true;
            break;
        }
        out.push_str(&line_str);
        last_emitted = line_num;
    }

    if byte_truncated {
        let notice = format!(
            "... (truncated at 32 KiB after line {last_emitted} of {total_lines})\n"
        );
        append_within_byte_cap(&mut out, &notice, READ_FILE_OUTPUT_MAX_BYTES);
    } else if was_line_capped {
        let next_start = last_emitted.saturating_add(1);
        let notice = format!(
            "... (capped at {READ_FILE_MAX_LINES} lines; showing {start}..{last_emitted} of {total_lines} — call read_file with start={next_start} to continue)\n"
        );
        append_within_byte_cap(&mut out, &notice, READ_FILE_OUTPUT_MAX_BYTES);
    }

    (out, false)
}

/// Search tracked and working-tree files for an exact literal substring (case-sensitive).
pub fn execute_search_code(
    repo_root: &Path,
    query: &str,
    path: Option<&str>,
) -> (String, bool) {
    if query.trim().is_empty() {
        return ("Search query must not be empty or whitespace-only".to_string(), true);
    }
    if query.chars().count() > SEARCH_QUERY_MAX_CHARS {
        return (
            format!(
                "Search query exceeds maximum length of {SEARCH_QUERY_MAX_CHARS} characters"
            ),
            true,
        );
    }

    let canon_root_raw = match std::fs::canonicalize(repo_root) {
        Ok(p) => p,
        Err(e) => {
            return (
                format!(
                    "Failed to canonicalize repository root '{}': {e}",
                    repo_root.display()
                ),
                true,
            );
        }
    };
    let canon_root = strip_windows_verbatim_prefix(&canon_root_raw);

    let search_target = match resolve_search_target(repo_root, &canon_root, path) {
        Ok(p) => p,
        Err(msg) => return (msg, true),
    };

    if !search_target.exists() {
        return (
            format!(
                "Search path '{}' does not exist",
                path.unwrap_or(".")
            ),
            true,
        );
    }

    let mut files_scanned: usize = 0;
    let mut hit_file_cap = false;
    let mut hit_match_cap = false;
    let mut hit_byte_cap = false;
    let mut total_bytes: usize = 0;
    let mut match_lines: Vec<String> = Vec::new();
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();

    if search_target.is_file() {
        files_scanned = 1;
        search_single_file(
            &canon_root,
            &search_target,
            query,
            &mut match_lines,
            &mut total_bytes,
            &mut hit_match_cap,
            &mut hit_byte_cap,
        );
    } else if search_target.is_dir() {
        let canon_start = match std::fs::canonicalize(&search_target) {
            Ok(p) => strip_windows_verbatim_prefix(&p),
            Err(e) => {
                return (
                    format!("Failed to canonicalize search directory: {e}"),
                    true,
                );
            }
        };
        if !canon_start.starts_with(&canon_root) || contains_git_component(&canon_start, &canon_root) {
            return (
                "Search path resolves outside repository root or inside '.git'".to_string(),
                true,
            );
        }
        visited_dirs.insert(canon_start.clone());
        walk_and_search_dir(
            &canon_root,
            &canon_start,
            0,
            query,
            &mut visited_dirs,
            &mut files_scanned,
            &mut hit_file_cap,
            &mut match_lines,
            &mut total_bytes,
            &mut hit_match_cap,
            &mut hit_byte_cap,
        );
    } else {
        return (
            format!(
                "Search path '{}' is neither a regular file nor a directory",
                path.unwrap_or(".")
            ),
            true,
        );
    }

    if match_lines.is_empty() {
        let note = if hit_file_cap {
            format!(" (stopped after scanning {SEARCH_MAX_FILES} files)")
        } else {
            String::new()
        };
        return (
            format!("No matches found for '{query}' (scanned {files_scanned} files){note}."),
            false,
        );
    }

    let mut out = match_lines.concat();
    let mut notes = Vec::new();
    if hit_match_cap {
        notes.push(format!("capped at {SEARCH_MAX_MATCHES} matches"));
    }
    if hit_file_cap {
        notes.push(format!("file scan capped at {SEARCH_MAX_FILES} files"));
    }
    if hit_byte_cap {
        notes.push("output capped at 16 KiB".to_string());
    }
    if !notes.is_empty() {
        let footer = format!("... (search truncated: {})\n", notes.join(", "));
        append_within_byte_cap(&mut out, &footer, SEARCH_OUTPUT_MAX_BYTES);
    }

    (out, false)
}

/// Inspect a single commit's metadata and diff via `git show`, optionally scoped to one path.
pub fn execute_git_show_commit(
    repo_root: &Path,
    sha: &str,
    path: Option<&str>,
) -> (String, bool) {
    let pinned_oid = match guardrail::validate_git_commit_ref(repo_root, sha) {
        Ok(oid) => oid,
        Err(e) => return (e.to_string(), true),
    };

    let rel_filter: Option<String> = match path {
        Some(raw) if !raw.trim().is_empty() => {
            let trimmed = raw.trim();
            let validated = match guardrail::validate_repo_relative_read_path(repo_root, trimmed) {
                Ok(p) => p,
                Err(e) => return (e.to_string(), true),
            };
            let canon_root_raw = match std::fs::canonicalize(repo_root) {
                Ok(p) => p,
                Err(e) => {
                    return (
                        format!("Failed to canonicalize repository root: {e}"),
                        true,
                    );
                }
            };
            let canon_root = strip_windows_verbatim_prefix(&canon_root_raw);
            let rel = validated
                .strip_prefix(&canon_root)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| trimmed.replace('\\', "/"));
            if rel.is_empty() {
                None
            } else {
                Some(rel)
            }
        }
        _ => None,
    };

    let mut cmd = Command::new("git");
    cmd.args([
        "--no-pager",
        "show",
        "--no-ext-diff",
        "--no-textconv",
        "--stat",
        "-p",
        &pinned_oid,
    ]);
    if let Some(ref rel) = rel_filter {
        cmd.arg("--").arg(rel);
    }

    cmd.current_dir(repo_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env("SSH_ASKPASS_REQUIRE", "never");

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return (format!("Failed to spawn git show: {e}"), true),
    };

    let (tx, rx) = mpsc::channel::<(bool, String)>();
    let stdout_handle = child.stdout.take().map(|out| {
        let tx_out = tx.clone();
        std::thread::spawn(move || pump_stream(out, false, tx_out))
    });
    let stderr_handle = child.stderr.take().map(|err| {
        let tx_err = tx.clone();
        std::thread::spawn(move || pump_stream(err, true, tx_err))
    });
    drop(tx);

    let timeout = Duration::from_secs(GIT_SHOW_TIMEOUT_SECS);
    let started = Instant::now();
    let mut stdout_buf = String::new();
    let mut stderr_buf = String::new();
    let mut status_opt = None;

    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok((is_stderr, text)) => {
                if is_stderr {
                    if stderr_buf.len() < GIT_SHOW_OUTPUT_MAX_BYTES * 2 {
                        stderr_buf.push_str(&text);
                    }
                } else if stdout_buf.len() < GIT_SHOW_OUTPUT_MAX_BYTES * 4 {
                    stdout_buf.push_str(&text);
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
            return (
                format!(
                    "git show {pinned_oid} timed out after {GIT_SHOW_TIMEOUT_SECS}s"
                ),
                true,
            );
        }
    }

    if let Some(h) = stdout_handle {
        let _ = h.join();
    }
    if let Some(h) = stderr_handle {
        let _ = h.join();
    }

    let Some(status) = status_opt else {
        return ("git show failed to return exit status".to_string(), true);
    };

    if !status.success() {
        let err_msg = stderr_buf.trim();
        let out_msg = stdout_buf.trim();
        let detail = if !err_msg.is_empty() {
            err_msg
        } else if !out_msg.is_empty() {
            out_msg
        } else {
            "unknown git show error"
        };
        return (
            cap_chars_utf8(&format!("git show {pinned_oid} failed: {detail}"), 2_000),
            true,
        );
    }

    let mut out = String::new();
    let mut line_truncated = false;
    let mut byte_truncated = false;

    for (line_count, line) in stdout_buf.lines().enumerate() {
        if line_count >= GIT_SHOW_MAX_LINES {
            line_truncated = true;
            break;
        }
        let line_str = format!("{line}\n");
        if out.len() + line_str.len() > GIT_SHOW_OUTPUT_MAX_BYTES {
            if out.is_empty() {
                let avail = GIT_SHOW_OUTPUT_MAX_BYTES.saturating_sub(64);
                out.push_str(slice_utf8_bytes(line, avail));
                out.push('\n');
            }
            byte_truncated = true;
            break;
        }
        out.push_str(&line_str);
    }

    if line_truncated || byte_truncated {
        let reason = if line_truncated && byte_truncated {
            "400 lines / 16 KiB"
        } else if line_truncated {
            "400 lines"
        } else {
            "16 KiB"
        };
        let footer = format!("... (git show output truncated at {reason})\n");
        append_within_byte_cap(&mut out, &footer, GIT_SHOW_OUTPUT_MAX_BYTES);
    }

    (out, false)
}

/// List all active merge/rebase conflicts in the repository with types, lockfile flags,
/// hunk counts, and first hunk header/branch summaries.
pub fn execute_list_all_conflicts(repo_root: &Path) -> (String, bool) {
    let state = match probe_repo_state(repo_root) {
        Ok(s) => s,
        Err(e) => return (format!("Failed to inspect repository conflicts: {e}"), true),
    };

    let op_str = state
        .ongoing_operation
        .as_ref()
        .map(|o| o.to_string())
        .unwrap_or_else(|| "NONE".to_string());

    let total = state.conflicts.len();
    let mut out = format!("ONGOING_OP: {op_str}\nTOTAL_CONFLICTS: {total}\n");

    if total == 0 {
        out.push_str("No active conflicts.\n");
        return (out, false);
    }

    let mut truncated_by_count = total > CONFLICTS_MAX_ENTRIES;
    let mut truncated_by_bytes = false;

    for (idx, conflict) in state
        .conflicts
        .iter()
        .take(CONFLICTS_MAX_ENTRIES)
        .enumerate()
    {
        let lockfile = is_generated_lockfile(&conflict.path);
        let hunk_count = conflict.hunks.len();
        let hunk_summary = match conflict.primary_hunk.as_ref().or_else(|| conflict.hunks.first()) {
            Some(h) => {
                let first_line = h
                    .raw_lines
                    .first()
                    .or_else(|| h.ours_content.first())
                    .map(|l| clip_line_chars(l.trim(), 80))
                    .unwrap_or_default();
                if first_line.is_empty() {
                    format!(
                        "ours={}, theirs={}, lines={}",
                        h.ours_branch, h.theirs_branch, h.total_lines
                    )
                } else {
                    format!(
                        "ours={}, theirs={}, lines={}, header=`{}`",
                        h.ours_branch, h.theirs_branch, h.total_lines, first_line
                    )
                }
            }
            None => "no inline hunk".to_string(),
        };

        let entry_line = format!(
            "{}. {} | type={} | lockfile={} | hunks={} | {}\n",
            idx + 1,
            conflict.path,
            conflict.conflict_type,
            lockfile,
            hunk_count,
            hunk_summary
        );

        if out.len() + entry_line.len() > CONFLICTS_OUTPUT_MAX_BYTES {
            truncated_by_bytes = true;
            truncated_by_count = false;
            break;
        }
        out.push_str(&entry_line);
    }

    if truncated_by_count || truncated_by_bytes {
        let footer = if truncated_by_count {
            format!(
                "... (showing first {CONFLICTS_MAX_ENTRIES} of {total} conflicts)\n"
            )
        } else {
            format!("... (conflict list truncated at 16 KiB; total {total})\n")
        };
        append_within_byte_cap(&mut out, &footer, CONFLICTS_OUTPUT_MAX_BYTES);
    }

    (out, false)
}

// ─────────────────────────────────────────────────────────────────────────────
// Helpers
// ─────────────────────────────────────────────────────────────────────────────

fn resolve_search_target(
    repo_root: &Path,
    canon_root: &Path,
    path: Option<&str>,
) -> Result<PathBuf, String> {
    let Some(raw) = path else {
        return Ok(canon_root.to_path_buf());
    };
    let normalized = raw.trim().replace('\\', "/");
    if normalized.is_empty() || normalized == "." || normalized == "./" {
        return Ok(canon_root.to_path_buf());
    }
    if normalized == "/" {
        return Err("Absolute path '/' is not permitted in search_code".to_string());
    }
    let trimmed = normalized.trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(format!("Invalid search path '{raw}'"));
    }
    if trimmed == "." {
        return Ok(canon_root.to_path_buf());
    }

    guardrail::validate_repo_relative_read_path(repo_root, trimmed).map_err(|e| e.to_string())
}

#[allow(clippy::too_many_arguments)]
fn walk_and_search_dir(
    canon_root: &Path,
    dir: &Path,
    depth: usize,
    query: &str,
    visited_dirs: &mut HashSet<PathBuf>,
    files_scanned: &mut usize,
    hit_file_cap: &mut bool,
    match_lines: &mut Vec<String>,
    total_bytes: &mut usize,
    hit_match_cap: &mut bool,
    hit_byte_cap: &mut bool,
) {
    if depth >= SEARCH_MAX_DEPTH || *hit_file_cap || *hit_match_cap || *hit_byte_cap {
        return;
    }

    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return;
    };

    let mut entries: Vec<PathBuf> = read_dir
        .filter_map(|e| e.ok().map(|de| de.path()))
        .collect();
    entries.sort_by(|a, b| {
        let a_str = a.to_string_lossy();
        let b_str = b.to_string_lossy();
        a_str.cmp(&b_str)
    });

    for entry_path in entries {
        if *hit_file_cap || *hit_match_cap || *hit_byte_cap {
            break;
        }

        let Some(name_os) = entry_path.file_name() else {
            continue;
        };
        let name = name_os.to_string_lossy();
        if name.eq_ignore_ascii_case(".git") || SKIPPED_SEARCH_DIRS.contains(&name.as_ref()) {
            continue;
        }

        let Ok(meta) = std::fs::symlink_metadata(&entry_path) else {
            continue;
        };

        if meta.file_type().is_symlink() {
            let Ok(canon_target_raw) = std::fs::canonicalize(&entry_path) else {
                continue;
            };
            let canon_target = strip_windows_verbatim_prefix(&canon_target_raw);
            if !canon_target.starts_with(canon_root)
                || contains_git_component(&canon_target, canon_root)
            {
                continue;
            }
            if canon_target.is_dir() {
                if depth + 1 >= SEARCH_MAX_DEPTH {
                    continue;
                }
                if !visited_dirs.insert(canon_target.clone()) {
                    continue;
                }
                walk_and_search_dir(
                    canon_root,
                    &canon_target,
                    depth + 1,
                    query,
                    visited_dirs,
                    files_scanned,
                    hit_file_cap,
                    match_lines,
                    total_bytes,
                    hit_match_cap,
                    hit_byte_cap,
                );
            } else if canon_target.is_file() {
                if *files_scanned >= SEARCH_MAX_FILES {
                    *hit_file_cap = true;
                    break;
                }
                *files_scanned += 1;
                let display_rel = entry_path
                    .strip_prefix(canon_root)
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_else(|_| name.to_string());
                search_file_with_rel(
                    &display_rel,
                    &canon_target,
                    query,
                    match_lines,
                    total_bytes,
                    hit_match_cap,
                    hit_byte_cap,
                );
            }
            continue;
        }

        if meta.is_dir() {
            if depth + 1 >= SEARCH_MAX_DEPTH {
                continue;
            }
            let Ok(canon_sub_raw) = std::fs::canonicalize(&entry_path) else {
                continue;
            };
            let canon_sub = strip_windows_verbatim_prefix(&canon_sub_raw);
            if !canon_sub.starts_with(canon_root)
                || contains_git_component(&canon_sub, canon_root)
                || !visited_dirs.insert(canon_sub.clone())
            {
                continue;
            }
            walk_and_search_dir(
                canon_root,
                &canon_sub,
                depth + 1,
                query,
                visited_dirs,
                files_scanned,
                hit_file_cap,
                match_lines,
                total_bytes,
                hit_match_cap,
                hit_byte_cap,
            );
        } else if meta.is_file() {
            if *files_scanned >= SEARCH_MAX_FILES {
                *hit_file_cap = true;
                break;
            }
            *files_scanned += 1;
            search_single_file(
                canon_root,
                &entry_path,
                query,
                match_lines,
                total_bytes,
                hit_match_cap,
                hit_byte_cap,
            );
        }
    }
}

fn search_single_file(
    canon_root: &Path,
    file_path: &Path,
    query: &str,
    match_lines: &mut Vec<String>,
    total_bytes: &mut usize,
    hit_match_cap: &mut bool,
    hit_byte_cap: &mut bool,
) {
    let canon_file = std::fs::canonicalize(file_path)
        .map(|p| strip_windows_verbatim_prefix(&p))
        .unwrap_or_else(|_| file_path.to_path_buf());
    let rel = file_path
        .strip_prefix(canon_root)
        .or_else(|_| canon_file.strip_prefix(canon_root))
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| file_path.to_string_lossy().replace('\\', "/"));

    search_file_with_rel(
        &rel,
        file_path,
        query,
        match_lines,
        total_bytes,
        hit_match_cap,
        hit_byte_cap,
    );
}

fn search_file_with_rel(
    rel_path: &str,
    file_path: &Path,
    query: &str,
    match_lines: &mut Vec<String>,
    total_bytes: &mut usize,
    hit_match_cap: &mut bool,
    hit_byte_cap: &mut bool,
) {
    let Ok(meta) = std::fs::metadata(file_path) else {
        return;
    };
    if !meta.is_file() || meta.len() > SEARCH_MAX_FILE_BYTES {
        return;
    }
    let Ok(bytes) = std::fs::read(file_path) else {
        return;
    };
    if bytes.len() as u64 > SEARCH_MAX_FILE_BYTES || bytes.contains(&0) {
        return;
    }
    let Ok(text) = String::from_utf8(bytes) else {
        return;
    };

    for (idx, line) in text.lines().enumerate() {
        if !line.contains(query) {
            continue;
        }
        if match_lines.len() >= SEARCH_MAX_MATCHES {
            *hit_match_cap = true;
            break;
        }
        let clipped = clip_line_chars(line, SEARCH_MAX_LINE_CHARS);
        let formatted = format!("{rel_path}:{}: {clipped}\n", idx + 1);
        if *total_bytes + formatted.len() > SEARCH_OUTPUT_MAX_BYTES {
            *hit_byte_cap = true;
            break;
        }
        *total_bytes += formatted.len();
        match_lines.push(formatted);
    }
}

fn contains_git_component(path: &Path, canon_root: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(canon_root) else {
        return true;
    };
    rel.components().any(|c| {
        matches!(c, std::path::Component::Normal(os) if os.to_string_lossy().eq_ignore_ascii_case(".git"))
    })
}

fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

fn pump_stream<R: Read>(reader: R, is_stderr: bool, tx: mpsc::Sender<(bool, String)>) {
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

fn clip_line_chars(line: &str, max_chars: usize) -> String {
    let count = line.chars().count();
    if count <= max_chars {
        return line.to_string();
    }
    if max_chars <= 3 {
        return line.chars().take(max_chars).collect();
    }
    let prefix: String = line.chars().take(max_chars - 3).collect();
    format!("{prefix}...")
}

fn slice_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn append_within_byte_cap(out: &mut String, footer: &str, max_bytes: usize) {
    if out.len() + footer.len() <= max_bytes {
        out.push_str(footer);
        return;
    }
    if footer.len() >= max_bytes {
        return;
    }
    let target_len = max_bytes - footer.len();
    let mut cut = target_len.min(out.len());
    while cut > 0 && !out.is_char_boundary(cut) {
        cut -= 1;
    }
    out.truncate(cut);
    out.push_str(footer);
}

fn cap_chars_utf8(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let total_chars = text.chars().count();
    if total_chars <= max_chars {
        return text.to_string();
    }
    let suffix = "\n... (truncated)";
    let suffix_chars = suffix.chars().count();
    if max_chars > suffix_chars {
        let keep = max_chars - suffix_chars;
        let end_idx = text
            .char_indices()
            .nth(keep)
            .map(|(i, _)| i)
            .unwrap_or(text.len());
        format!("{}{}", &text[..end_idx], suffix)
    } else {
        let end_idx = text
            .char_indices()
            .nth(max_chars)
            .map(|(i, _)| i)
            .unwrap_or(text.len());
        text[..end_idx].to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_git_repo_with_commits(dir: &Path) -> (String, String) {
        let repo = git2::Repository::init(dir).unwrap();
        let sig = git2::Signature::now("Tester", "tester@example.com").unwrap();

        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/lib.rs"), "pub fn v1() -> i32 { 1 }\n").unwrap();
        std::fs::write(dir.join("README.md"), "# Demo\n").unwrap();

        let mut idx = repo.index().unwrap();
        idx.add_path(Path::new("src/lib.rs")).unwrap();
        idx.add_path(Path::new("README.md")).unwrap();
        idx.write().unwrap();
        let tree1 = repo.find_tree(idx.write_tree().unwrap()).unwrap();
        let oid1 = repo
            .commit(Some("HEAD"), &sig, &sig, "initial commit", &tree1, &[])
            .unwrap();

        std::fs::write(
            dir.join("src/lib.rs"),
            "pub fn v1() -> i32 { 1 }\npub fn v2() -> i32 { 2 }\n",
        )
        .unwrap();
        idx.add_path(Path::new("src/lib.rs")).unwrap();
        idx.write().unwrap();
        let tree2 = repo.find_tree(idx.write_tree().unwrap()).unwrap();
        let c1 = repo.find_commit(oid1).unwrap();
        let oid2 = repo
            .commit(Some("HEAD"), &sig, &sig, "add v2", &tree2, &[&c1])
            .unwrap();

        (oid1.to_string(), oid2.to_string())
    }

    #[test]
    fn test_read_file_bounds_empty_overflow_and_lockfile_allowed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("empty.txt"), "").unwrap();
        std::fs::write(root.join("Cargo.lock"), "[[package]]\nname = \"demo\"\n").unwrap();

        let numbered: String = (1..=450).map(|i| format!("line_{i}\n")).collect();
        std::fs::write(root.join("src/many.rs"), numbered).unwrap();

        // Empty file returns clean non-error message
        let (out_empty, err_empty) = execute_read_file(root, "empty.txt", None, None);
        assert!(!err_empty);
        assert_eq!(out_empty, "(empty file — 0 lines)");

        // Lockfile reads are permitted
        let (out_lock, err_lock) = execute_read_file(root, "Cargo.lock", Some(1), Some(2));
        assert!(!err_lock);
        assert!(out_lock.contains("1: [[package]]"));

        // 400-line clamp & overflow-safe start=usize::MAX
        let (out_many, err_many) = execute_read_file(root, "src/many.rs", Some(1), Some(500));
        assert!(!err_many);
        assert!(out_many.contains("1: line_1"));
        assert!(out_many.contains("400: line_400"));
        assert!(!out_many.contains("401: line_401"));

        let (_, err_overflow) = execute_read_file(root, "src/many.rs", Some(usize::MAX), None);
        assert!(err_overflow);

        // end < start returns error
        let (_, err_range) = execute_read_file(root, "src/many.rs", Some(10), Some(5));
        assert!(err_range);

        // 32 KiB cap
        let huge_line = "x".repeat(200);
        let huge_content: String = (1..=300).map(|i| format!("{i}_{huge_line}\n")).collect();
        std::fs::write(root.join("src/huge_lines.txt"), huge_content).unwrap();
        let (out_huge, err_huge) =
            execute_read_file(root, "src/huge_lines.txt", Some(1), Some(300));
        assert!(!err_huge);
        assert!(out_huge.len() <= READ_FILE_OUTPUT_MAX_BYTES);
        assert!(out_huge.contains("truncated at 32 KiB"));

        // > 2 MiB rejected
        let over_2mib = vec![b'a'; (2 * 1024 * 1024) + 10];
        std::fs::write(root.join("src/too_big.txt"), over_2mib).unwrap();
        let (_, err_big) = execute_read_file(root, "src/too_big.txt", None, None);
        assert!(err_big);

        // Binary / NUL rejected
        std::fs::write(root.join("src/bin.dat"), b"abc\0def").unwrap();
        let (_, err_bin) = execute_read_file(root, "src/bin.dat", None, None);
        assert!(err_bin);
    }

    #[test]
    fn test_read_file_blocks_git_and_traversal_and_caps_utf8_max_chars() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".git/config"), "[core]\n").unwrap();
        std::fs::write(root.join("utf8.txt"), "αβγδεζηθικλμνξοπρστυφχψω\n").unwrap();

        assert!(execute_read_file(root, ".git/config", None, None).1);
        assert!(execute_read_file(root, ".GIT/config", None, None).1);
        assert!(execute_read_file(root, "../escape.txt", None, None).1);

        let call = ReadOnlyToolCall::ReadFile {
            path: "utf8.txt".to_string(),
            start: None,
            end: None,
        };
        let (capped, is_err) = execute_read_only_tool(root, &call, 12);
        assert!(!is_err);
        assert!(capped.chars().count() <= 12);
    }

    #[test]
    fn test_search_code_bounds_directory_prefix_and_symlink_cycles() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("src/sub")).unwrap();
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();

        std::fs::write(root.join("src/a.rs"), "fn needle_fn() {}\n").unwrap();
        std::fs::write(root.join("src/sub/b.rs"), "let x = needle_fn();\n").unwrap();
        std::fs::write(root.join("README.md"), "needle_fn in readme\n").unwrap();
        std::fs::write(root.join("target/debug/out.txt"), "needle_fn in target\n").unwrap();
        std::fs::write(root.join(".git/HEAD"), "needle_fn in git\n").unwrap();

        // Reject empty / whitespace / >256 query
        assert!(execute_search_code(root, "", None).1);
        assert!(execute_search_code(root, "   ", None).1);
        let too_long = "q".repeat(257);
        assert!(execute_search_code(root, &too_long, None).1);

        // Reject bare "/"
        assert!(execute_search_code(root, "needle_fn", Some("/")).1);

        // Empty / "." / "./" search entire repo (skipping target and .git)
        for root_opt in [None, Some(""), Some("."), Some("./")] {
            let (out, is_err) = execute_search_code(root, "needle_fn", root_opt);
            assert!(!is_err);
            assert!(out.contains("README.md:1:"));
            assert!(out.contains("src/a.rs:1:"));
            assert!(out.contains("src/sub/b.rs:1:"));
            assert!(!out.contains("target/"));
            assert!(!out.contains(".git/"));
        }

        // Directory prefix with trailing '/' works
        let (sub_out, sub_err) = execute_search_code(root, "needle_fn", Some("src/"));
        assert!(!sub_err);
        assert!(sub_out.contains("src/a.rs:1:"));
        assert!(sub_out.contains("src/sub/b.rs:1:"));
        assert!(!sub_out.contains("README.md"));

        // Intra-repo symlink / junction cycle does not hang or infinite-loop
        let cycle_link = root.join("src/sub/loop_to_src");
        let link_created = if cfg!(windows) {
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&cycle_link)
                .arg(root.join("src"))
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        } else {
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(root.join("src"), &cycle_link).is_ok()
            }
            #[cfg(not(unix))]
            {
                false
            }
        };
        if link_created {
            let (cyc_out, cyc_err) = execute_search_code(root, "needle_fn", Some("src"));
            assert!(!cyc_err);
            assert!(cyc_out.contains("src/a.rs:1:"));
        }

        // 50 match cap + deterministic lexicographical order
        let many_matches: String = (1..=80).map(|i| format!("hit_{i}_token\n")).collect();
        std::fs::write(root.join("src/hits.txt"), many_matches).unwrap();
        let (capped_out, capped_err) = execute_search_code(root, "hit_", Some("src/hits.txt"));
        assert!(!capped_err);
        assert!(capped_out.contains("hit_1_token"));
        assert!(capped_out.contains("hit_50_token"));
        assert!(!capped_out.contains("hit_51_token"));
        assert!(capped_out.contains("capped at 50 matches"));
    }

    #[test]
    fn test_git_show_commit_pinned_oid_and_flag_injection_rejection() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (oid1, oid2) = init_git_repo_with_commits(tmp.path());

        let (out, is_err) = execute_git_show_commit(tmp.path(), "HEAD", Some("src/lib.rs"));
        assert!(!is_err, "git_show_commit failed: {out}");
        assert!(out.contains(&oid2[..7]));
        assert!(out.contains("pub fn v2()"));
        assert!(!out.contains("README.md"));

        let (out_parent, err_parent) = execute_git_show_commit(tmp.path(), "HEAD~1", None);
        assert!(!err_parent, "git_show_commit HEAD~1 failed: {out_parent}");
        assert!(out_parent.contains(&oid1[..7]));
        assert!(out_parent.contains("initial commit"));

        // Flag injection / range / .git path blocked
        assert!(execute_git_show_commit(tmp.path(), "--output=/tmp/pwn", None).1);
        assert!(execute_git_show_commit(tmp.path(), "HEAD..HEAD~1", None).1);
        assert!(execute_git_show_commit(tmp.path(), "HEAD", Some(".git/config")).1);
    }

    #[test]
    fn test_list_all_conflicts_formats_active_conflicts_and_lockfile_flag() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        let repo = git2::Repository::init(root).unwrap();
        let sig = git2::Signature::now("Tester", "tester@example.com").unwrap();

        std::fs::write(root.join("main.rs"), "fn a() {}\n").unwrap();
        std::fs::write(root.join("Cargo.lock"), "v1\n").unwrap();
        let mut idx = repo.index().unwrap();
        idx.add_path(Path::new("main.rs")).unwrap();
        idx.add_path(Path::new("Cargo.lock")).unwrap();
        idx.write().unwrap();
        let base_tree = repo.find_tree(idx.write_tree().unwrap()).unwrap();
        let base_oid = repo
            .commit(Some("HEAD"), &sig, &sig, "base", &base_tree, &[])
            .unwrap();
        let base_commit = repo.find_commit(base_oid).unwrap();

        // Create branch `theirs`
        repo.branch("theirs", &base_commit, false).unwrap();

        // Commit on HEAD (main)
        std::fs::write(root.join("main.rs"), "fn a() { println!(\"ours\"); }\n").unwrap();
        std::fs::write(root.join("Cargo.lock"), "v2-ours\n").unwrap();
        idx.add_path(Path::new("main.rs")).unwrap();
        idx.add_path(Path::new("Cargo.lock")).unwrap();
        idx.write().unwrap();
        let ours_tree = repo.find_tree(idx.write_tree().unwrap()).unwrap();
        let _ours_oid = repo
            .commit(Some("HEAD"), &sig, &sig, "ours", &ours_tree, &[&base_commit])
            .unwrap();

        // Commit on `theirs`
        let theirs_ref = repo.find_branch("theirs", git2::BranchType::Local).unwrap();
        let theirs_target = theirs_ref.into_reference();
        repo.set_head(theirs_target.name().unwrap()).unwrap();
        repo.checkout_head(Some(git2::build::CheckoutBuilder::new().force())).unwrap();

        std::fs::write(root.join("main.rs"), "fn a() { println!(\"theirs\"); }\n").unwrap();
        std::fs::write(root.join("Cargo.lock"), "v2-theirs\n").unwrap();
        idx.add_path(Path::new("main.rs")).unwrap();
        idx.add_path(Path::new("Cargo.lock")).unwrap();
        idx.write().unwrap();
        let theirs_tree = repo.find_tree(idx.write_tree().unwrap()).unwrap();
        let theirs_oid = repo
            .commit(Some("HEAD"), &sig, &sig, "theirs", &theirs_tree, &[&base_commit])
            .unwrap();

        // Switch back to main/master and run `git merge theirs` to produce real conflicts
        let default_branch = if repo.find_branch("main", git2::BranchType::Local).is_ok() {
            "main"
        } else {
            "master"
        };
        repo.set_head(&format!("refs/heads/{default_branch}")).unwrap();
        repo.checkout_head(Some(git2::build::CheckoutBuilder::new().force())).unwrap();
        let merge_out = Command::new("git")
            .args(["merge", &theirs_oid.to_string()])
            .current_dir(root)
            .output()
            .unwrap();
        assert!(!merge_out.status.success());

        let (list_out, is_err) = execute_list_all_conflicts(root);
        assert!(!is_err);
        assert!(list_out.contains("TOTAL_CONFLICTS: 2"));
        assert!(list_out.contains("Cargo.lock"));
        assert!(list_out.contains("lockfile=true"));
        assert!(list_out.contains("main.rs"));
        assert!(list_out.contains("lockfile=false"));
    }
}
