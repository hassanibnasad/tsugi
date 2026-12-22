//! # Layer 4a: Deterministic Policy Guardrail
//!
//! Scans every command in a [`ResolutionPlan`] before execution. Destructive operations
//! are intercepted and either:
//! - **Rewritten** to safer equivalents (e.g., `--force` → `--force-with-lease`)
//! - **Blocked** with an explanation if no safe equivalent exists
//! - **Flagged** for mandatory user confirmation
//!
//! This layer is purely deterministic — it uses regex/string matching, not AI inference.
//! It is the last line of defense between the model's output and the user's repository.

use std::path::{Path, PathBuf};

use tracing::{info, warn};

use crate::types::{ResolutionPlan, RiskTier, TsugiConfig, TsugiError};

/// Policy rules applied to every command before execution.
struct PolicyRule {
    /// Pattern to match in the command string.
    pattern: &'static str,
    /// Action to take when matched.
    action: PolicyAction,
    /// Human-readable reason for the policy.
    reason: &'static str,
}

enum PolicyAction {
    /// Block the command entirely.
    Block,
    /// Force user confirmation before execution.
    RequireConfirmation,
    /// Escalate the risk tier.
    EscalateRisk(RiskTier),
}

/// The complete set of safety policies.
static POLICIES: &[PolicyRule] = &[
    // ── Hard Reset ────────────────────────────────────────────────────
    PolicyRule {
        pattern: "git reset --hard",
        action: PolicyAction::RequireConfirmation,
        reason: "git reset --hard will permanently discard uncommitted changes",
    },
    // ── Clean ─────────────────────────────────────────────────────────
    PolicyRule {
        pattern: "git clean -fd",
        action: PolicyAction::RequireConfirmation,
        reason: "git clean will permanently delete untracked files",
    },
    PolicyRule {
        pattern: "git clean -fx",
        action: PolicyAction::RequireConfirmation,
        reason: "git clean -fx will delete untracked AND ignored files (including build artifacts)",
    },
    // ── Branch Deletion ──────────────────────────────────────────────
    PolicyRule {
        pattern: "git branch -D",
        action: PolicyAction::RequireConfirmation,
        reason: "Force-deleting a branch may lose unmerged commits",
    },
    // ── Checkout with discard ────────────────────────────────────────
    PolicyRule {
        pattern: "git checkout -- .",
        action: PolicyAction::RequireConfirmation,
        reason: "This will discard ALL unstaged changes in every tracked file",
    },
    // ── Force push to main/master ────────────────────────────────────
    PolicyRule {
        pattern: "git push --force-with-lease origin main",
        action: PolicyAction::EscalateRisk(RiskTier::HistoryRewrite),
        reason: "Force-pushing to main/master rewrites shared history",
    },
    PolicyRule {
        pattern: "git push --force-with-lease origin master",
        action: PolicyAction::EscalateRisk(RiskTier::HistoryRewrite),
        reason: "Force-pushing to main/master rewrites shared history",
    },
    // ── Stash drop ───────────────────────────────────────────────────
    PolicyRule {
        pattern: "git stash drop",
        action: PolicyAction::RequireConfirmation,
        reason: "Dropping a stash permanently deletes the stashed changes",
    },
    // ── Reflog expire ────────────────────────────────────────────────
    PolicyRule {
        pattern: "git reflog expire",
        action: PolicyAction::Block,
        reason: "Expiring reflog entries removes the safety net for recovery",
    },
    // ── GC prune ─────────────────────────────────────────────────────
    PolicyRule {
        pattern: "git gc --prune",
        action: PolicyAction::Block,
        reason: "Pruning garbage collection removes unreachable objects needed for recovery",
    },
    // ── Filter-branch / filter-repo ──────────────────────────────────
    PolicyRule {
        pattern: "git filter-branch",
        action: PolicyAction::Block,
        reason: "filter-branch rewrites entire history — use BFG Repo-Cleaner or git-filter-repo instead",
    },
];

/// Check if a space-separated pattern appears as a contiguous token sequence in the normalized command.
fn matches_command_pattern(cmd_tokens: &[String], pattern: &str) -> bool {
    let pat_tokens = shlex::split(pattern)
        .unwrap_or_else(|| pattern.split_whitespace().map(|s| s.to_string()).collect());
    if pat_tokens.is_empty() || cmd_tokens.is_empty() || pat_tokens.len() > cmd_tokens.len() {
        return false;
    }
    cmd_tokens
        .windows(pat_tokens.len())
        .any(|window| window == pat_tokens.as_slice())
}

/// Split a command string on unquoted `&&` operators while rejecting shell metacharacters.
///
/// Guarantees that every returned segment parses cleanly via `shlex::split` and starts with `git`.
pub fn split_git_command_chain(cmd: &str) -> Result<Vec<Vec<String>>, TsugiError> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return Err(TsugiError::PolicyViolation(
            "Empty command step encountered".to_string(),
        ));
    }

    let mut segments = Vec::new();
    let mut current = String::new();
    let mut chars = trimmed.chars().peekable();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    while let Some(c) = chars.next() {
        if escaped {
            current.push(c);
            escaped = false;
            continue;
        }

        if c == '\\' && !in_single {
            current.push(c);
            escaped = true;
            continue;
        }

        if c == '\'' && !in_double {
            in_single = !in_single;
            current.push(c);
            continue;
        }

        if c == '"' && !in_single {
            in_double = !in_double;
            current.push(c);
            continue;
        }

        // Forbid command substitution / backticks even in double quotes
        if !in_single && (c == '`' || (c == '$' && chars.peek() == Some(&'('))) {
            return Err(TsugiError::PolicyViolation(format!(
                "Command '{}' contains forbidden shell substitution syntax",
                cmd
            )));
        }

        if !in_single && !in_double {
            if matches!(c, ';' | '|' | '\n' | '\r' | '>' | '<') {
                return Err(TsugiError::PolicyViolation(format!(
                    "Command '{}' contains forbidden shell operator '{}'",
                    cmd, c
                )));
            }
            if c == '&' {
                if chars.peek() == Some(&'&') {
                    chars.next();
                    segments.push(current.trim().to_string());
                    current.clear();
                    continue;
                } else {
                    return Err(TsugiError::PolicyViolation(format!(
                        "Command '{}' contains unsupported background operator '&'",
                        cmd
                    )));
                }
            }
        }

        current.push(c);
    }

    if !current.trim().is_empty() {
        segments.push(current.trim().to_string());
    } else if !segments.is_empty() {
        return Err(TsugiError::PolicyViolation(format!(
            "Command '{}' has trailing '&&' with no following git command",
            cmd
        )));
    }

    let mut parsed_segments = Vec::with_capacity(segments.len());
    for seg in segments {
        let tokens = shlex::split(&seg).ok_or_else(|| {
            TsugiError::PolicyViolation(format!(
                "Command '{}' contains invalid quoting or escaping",
                cmd
            ))
        })?;
        if tokens.is_empty() {
            return Err(TsugiError::PolicyViolation(
                "Empty command segment encountered".to_string(),
            ));
        }
        if tokens[0] != "git" {
            return Err(TsugiError::PolicyViolation(format!(
                "Command '{}' was blocked (non-git command): only 'git' commands are permitted (found '{}')",
                cmd, tokens[0]
            )));
        }
        parsed_segments.push(tokens);
    }

    Ok(parsed_segments)
}

/// Check whether `tok` is a short flag cluster (e.g., `-f`, `-fu`, `-Df`) containing `flag`.
fn has_short_flag(tok: &str, flag: char) -> bool {
    tok.starts_with('-') && !tok.starts_with("--") && tok.len() >= 2 && tok[1..].contains(flag)
}

/// Detect dangerous Git config/alias/external-command flags before or after the subcommand.
fn detect_dangerous_git_flag(tokens: &[String]) -> Option<&'static str> {
    if tokens.is_empty() || tokens[0] != "git" {
        return None;
    }

    const FLAGS_WITH_VALUE: &[&str] = &[
        "-C",
        "--git-dir",
        "--work-tree",
        "--namespace",
        "--super-prefix",
    ];
    const BOOL_FLAGS: &[&str] = &[
        "--bare",
        "--no-pager",
        "-p",
        "--paginate",
        "--no-replace-objects",
        "--literal-pathspecs",
        "--glob-pathspecs",
        "--noglob-pathspecs",
        "--icase-pathspecs",
        "--no-optional-locks",
    ];

    let mut idx = 1;
    while idx < tokens.len() {
        let tok = tokens[idx].as_str();
        if tok == "-c"
            || (tok.starts_with("-c") && tok.len() > 2)
            || tok == "--config-env"
            || tok.starts_with("--config-env=")
        {
            return Some("Runtime git `-c`/`--config-env` overrides are blocked by security policy");
        }
        if tok == "--exec-path" || tok.starts_with("--exec-path=") {
            return Some("Overriding `--exec-path` is blocked by security policy");
        }
        if FLAGS_WITH_VALUE.contains(&tok) {
            idx += 2;
            continue;
        }
        if BOOL_FLAGS.contains(&tok)
            || tok.starts_with("--git-dir=")
            || tok.starts_with("--work-tree=")
            || tok.starts_with("--namespace=")
            || (tok.starts_with("-C") && tok.len() > 2)
        {
            idx += 1;
            continue;
        }
        // Reached subcommand; inspect remaining subcommand args for external hooks/file writes
        for arg in &tokens[idx + 1..] {
            let a = arg.as_str();
            if a == "--ext-diff"
                || a == "--exec"
                || a.starts_with("--exec=")
                || a == "--output"
                || a.starts_with("--output=")
                || a == "--upload-pack"
                || a.starts_with("--upload-pack=")
                || a == "--receive-pack"
                || a.starts_with("--receive-pack=")
            {
                return Some("External execution or file-redirect git option is blocked by security policy");
            }
        }
        break;
    }

    None
}

/// Skip global `git` flags (such as `-C <dir>`, `-c k=v`, `--git-dir <dir>`) and return
/// `(subcommand, remaining_args)`.
pub fn extract_git_subcommand(tokens: &[String]) -> Option<(&str, &[String])> {
    if tokens.is_empty() || tokens[0] != "git" {
        return None;
    }

    const FLAGS_WITH_VALUE: &[&str] = &[
        "-C",
        "-c",
        "--git-dir",
        "--work-tree",
        "--namespace",
        "--super-prefix",
        "--exec-path",
        "--config-env",
    ];
    const BOOL_FLAGS: &[&str] = &[
        "--bare",
        "--no-pager",
        "-p",
        "--paginate",
        "--no-replace-objects",
        "--literal-pathspecs",
        "--glob-pathspecs",
        "--noglob-pathspecs",
        "--icase-pathspecs",
        "--no-optional-locks",
    ];

    let mut idx = 1;
    while idx < tokens.len() {
        let tok = tokens[idx].as_str();
        if FLAGS_WITH_VALUE.contains(&tok) {
            idx += 2;
            continue;
        }
        if BOOL_FLAGS.contains(&tok)
            || tok.starts_with("--git-dir=")
            || tok.starts_with("--work-tree=")
            || tok.starts_with("--namespace=")
            || tok.starts_with("--exec-path=")
            || tok.starts_with("--config-env=")
        {
            idx += 1;
            continue;
        }
        if tok.starts_with("-C") && tok.len() > 2 {
            idx += 1;
            continue;
        }
        return Some((tok, &tokens[idx + 1..]));
    }

    None
}

/// Reconstruct a normalized token sequence `[git, subcommand, args...]` without leading global flags
/// so static policy patterns match even when global flags like `-C` are present.
fn normalize_subcommand_tokens(tokens: &[String]) -> Vec<String> {
    match extract_git_subcommand(tokens) {
        Some((subcmd, rest)) => {
            let mut norm = Vec::with_capacity(2 + rest.len());
            norm.push("git".to_string());
            norm.push(subcmd.to_string());
            norm.extend(rest.iter().cloned());
            norm
        }
        None => tokens.to_vec(),
    }
}

/// Deterministically derive the risk tier and confirmation requirement from parsed command tokens.
pub fn derive_command_risk(cmd_tokens: &[String]) -> (RiskTier, bool, Option<String>) {
    let Some((subcmd, args)) = extract_git_subcommand(cmd_tokens) else {
        return (RiskTier::ReadOnly, false, None);
    };

    match subcmd {
        // Read-only inspection commands
        "status" | "diff" | "log" | "show" | "rev-parse" | "cat-file" | "ls-files" | "merge-base" => {
            (RiskTier::ReadOnly, false, None)
        }

        // Branch operations
        "branch" => {
            let is_force_delete = args.iter().any(|t| has_short_flag(t, 'D'))
                || (args.iter().any(|t| has_short_flag(t, 'd') || t == "--delete")
                    && args.iter().any(|t| has_short_flag(t, 'f') || t == "--force"));
            let is_force_move_protected = args.iter().any(|t| has_short_flag(t, 'f') || t == "--force")
                && args.iter().any(|t| is_protected_branch_target(t));
            if is_force_delete {
                (
                    RiskTier::MutatingDangerous,
                    true,
                    Some("Force-deleting a branch can permanently lose unmerged commits".into()),
                )
            } else if is_force_move_protected {
                (
                    RiskTier::MutatingDangerous,
                    true,
                    Some("Force-moving a protected branch can discard commits".into()),
                )
            } else if args.is_empty()
                || args.iter().any(|t| t == "--list" || t == "-a" || t == "-r" || t == "--merged")
            {
                (RiskTier::ReadOnly, false, None)
            } else {
                (RiskTier::MutatingSafe, false, None)
            }
        }

        // Clean: any non-dry-run clean is dangerous
        "clean" => {
            let is_dry_run = args.iter().any(|t| t == "-n" || t == "--dry-run");
            if is_dry_run {
                (RiskTier::ReadOnly, false, None)
            } else {
                let deletes_ignored = args.iter().any(|t| {
                    t == "-x" || t == "-X" || (t.starts_with('-') && (t.contains('x') || t.contains('X')))
                });
                let reason = if deletes_ignored {
                    "git clean with -x will permanently delete untracked AND ignored files (including build artifacts, keys, and environment files)"
                } else {
                    "git clean will permanently delete untracked files from disk"
                };
                (RiskTier::MutatingDangerous, true, Some(reason.into()))
            }
        }

        // Reset
        "reset" => {
            let is_hard_or_merge = args.iter().any(|t| t == "--hard" || t == "--merge");
            if is_hard_or_merge {
                (
                    RiskTier::MutatingDangerous,
                    true,
                    Some("git reset --hard/--merge will permanently discard uncommitted changes".into()),
                )
            } else {
                (RiskTier::MutatingSafe, false, None)
            }
        }

        // Push
        "push" => {
            let is_force = args.iter().any(|t| {
                t == "--force"
                    || t.starts_with("--force=")
                    || has_short_flag(t, 'f')
                    || t == "--force-with-lease"
                    || t.starts_with("--force-with-lease=")
                    || (t.starts_with('+') && t.len() > 1 && !t.starts_with("++"))
            });
            let is_delete = args.iter().any(|t| t == "--delete" || (t.starts_with(':') && t.len() > 1));
            let targets_main = args.iter().any(|t| is_protected_branch_target(t));

            if is_force || is_delete {
                let reason = if targets_main {
                    "Force-pushing or deleting a remote protected branch rewrites shared history"
                } else {
                    "Force-pushing rewrites remote branch history"
                };
                (RiskTier::HistoryRewrite, true, Some(reason.into()))
            } else {
                (RiskTier::MutatingSafe, false, None)
            }
        }

        // Checkout & switch & restore
        "checkout" => {
            let is_force_discard = args.iter().any(|t| has_short_flag(t, 'f') || t == "--force" || t == "--discard-changes")
                || (args.iter().any(|t| t == "--") && args.iter().any(|t| t == "." || t == "*"));
            let is_force_reset_protected = args.iter().any(|t| has_short_flag(t, 'B'))
                && args.iter().any(|t| is_protected_branch_target(t));
            if is_force_discard || is_force_reset_protected {
                (
                    RiskTier::MutatingDangerous,
                    true,
                    Some("git checkout with force or discard flag will permanently overwrite working tree or protected branch".into()),
                )
            } else {
                (RiskTier::MutatingSafe, false, None)
            }
        }

        "switch" => {
            let is_force_protected = args.iter().any(|t| has_short_flag(t, 'C') || t == "--force-create")
                && args.iter().any(|t| is_protected_branch_target(t));
            let is_discard = args.iter().any(|t| has_short_flag(t, 'f') || t == "--discard-changes");
            if is_force_protected || is_discard {
                (
                    RiskTier::MutatingDangerous,
                    true,
                    Some("git switch with force/discard flag can overwrite uncommitted edits or protected branch".into()),
                )
            } else {
                (RiskTier::MutatingSafe, false, None)
            }
        }

        "restore" => {
            let is_staged_only = args.iter().any(|t| t == "--staged" || t == "-S")
                && !args.iter().any(|t| t == "--worktree" || t == "-W");
            if is_staged_only {
                (RiskTier::MutatingSafe, false, None)
            } else {
                let is_all = args.iter().any(|t| t == "." || t == "*");
                if is_all {
                    (
                        RiskTier::MutatingDangerous,
                        true,
                        Some("git restore . will discard all unstaged changes across the repository".into()),
                    )
                } else {
                    (RiskTier::MutatingSafe, false, None)
                }
            }
        }

        // Stash
        "stash" => {
            let is_drop_or_clear = args.iter().any(|t| t == "drop" || t == "clear");
            if is_drop_or_clear {
                (
                    RiskTier::MutatingDangerous,
                    true,
                    Some("Dropping or clearing stashes permanently deletes stashed changes".into()),
                )
            } else if args.len() == 1 && args.iter().any(|t| t == "list") {
                (RiskTier::ReadOnly, false, None)
            } else {
                (RiskTier::MutatingSafe, false, None)
            }
        }

        // Submodule / Worktree forced destructive variants
        "submodule" => {
            if args.iter().any(|t| t == "deinit") && args.iter().any(|t| t == "-f" || t == "--force") {
                (
                    RiskTier::MutatingDangerous,
                    true,
                    Some("Force-deinitializing submodules can discard local submodule modifications".into()),
                )
            } else if args.first().map(|s| s.as_str()) == Some("status") {
                (RiskTier::ReadOnly, false, None)
            } else {
                (RiskTier::MutatingSafe, false, None)
            }
        }

        "worktree" => {
            if args.iter().any(|t| t == "remove") && args.iter().any(|t| t == "-f" || t == "--force") {
                (
                    RiskTier::MutatingDangerous,
                    true,
                    Some("Force-removing a worktree deletes uncommitted changes inside that directory".into()),
                )
            } else if args.first().map(|s| s.as_str()) == Some("list") {
                (RiskTier::ReadOnly, false, None)
            } else {
                (RiskTier::MutatingSafe, false, None)
            }
        }

        // Blocked dangerous commands
        "filter-branch" | "filter-repo" => {
            (RiskTier::HistoryRewrite, true, Some("filter-branch rewrites entire repository history".into()))
        }

        // Default mutating commands
        "add" | "commit" | "merge" | "rebase" | "cherry-pick" | "revert" | "tag" | "fetch" | "pull" => {
            (RiskTier::MutatingSafe, false, None)
        }

        _ => (RiskTier::MutatingSafe, false, None),
    }
}

/// Rewrite `--force` / `-f` / `-fu` / `--force=*` / `+refspec` in a `git push` token slice into `--force-with-lease`.
fn rewrite_push_force_tokens(tokens: &mut Vec<String>) -> bool {
    let Some(("push", _)) = extract_git_subcommand(tokens) else {
        return false;
    };

    let mut rewritten = false;
    let mut has_lease = false;
    let mut new_tokens = Vec::with_capacity(tokens.len() + 1);

    for tok in tokens.iter() {
        if tok == "--force" || tok.starts_with("--force=") {
            rewritten = true;
        } else if has_short_flag(tok, 'f') {
            rewritten = true;
            let remaining: String = tok[1..].chars().filter(|&c| c != 'f').collect();
            if !remaining.is_empty() {
                new_tokens.push(format!("-{remaining}"));
            }
        } else if tok == "--force-with-lease" || tok.starts_with("--force-with-lease=") {
            has_lease = true;
            new_tokens.push(tok.clone());
        } else if tok.starts_with('+') && tok.len() > 1 && !tok.starts_with("++") {
            rewritten = true;
            new_tokens.push(tok.trim_start_matches('+').to_string());
        } else {
            new_tokens.push(tok.clone());
        }
    }

    if rewritten {
        if !has_lease {
            if let Some(pos) = new_tokens.iter().position(|t| t == "push") {
                new_tokens.insert(pos + 1, "--force-with-lease".to_string());
            } else {
                new_tokens.push("--force-with-lease".to_string());
            }
        }
        *tokens = new_tokens;
    }

    rewritten
}

/// Return true if a branch/refspec target matches any pattern in `patterns` (exact or trailing `*` prefix).
pub fn is_protected_branch_match(raw: &str, patterns: &[String]) -> bool {
    let trimmed = raw.trim().trim_start_matches('+');
    let dest = trimmed.rsplit(':').next().unwrap_or(trimmed);
    let normalized = dest
        .strip_prefix("refs/heads/")
        .or_else(|| {
            dest.strip_prefix("refs/remotes/")
                .and_then(|s| s.split_once('/').map(|(_, b)| b))
        })
        .unwrap_or(dest);
    patterns.iter().any(|pat| {
        let p = pat.trim();
        if let Some(prefix) = p.strip_suffix('*') {
            normalized.starts_with(prefix)
        } else {
            normalized == p
        }
    })
}

/// Return true if a branch/refspec target refers to a default protected branch (`main`, `master`, `release/*`).
pub fn is_protected_branch_target(raw: &str) -> bool {
    let defaults = [
        "main".to_string(),
        "master".to_string(),
        "release/*".to_string(),
    ];
    is_protected_branch_match(raw, &defaults)
}

fn check_protected_branch_mutation(
    tokens: &[String],
    full_cmd: &str,
    config: &TsugiConfig,
) -> Result<(), TsugiError> {
    if config.allow_protected_branch_rewrite {
        return Ok(());
    }
    let Some((subcmd, args)) = extract_git_subcommand(tokens) else {
        return Ok(());
    };
    let protected_patterns = &config.protected_branches;
    match subcmd {
        "push" => {
            let is_force = args.iter().any(|t| {
                t == "--force"
                    || t.starts_with("--force=")
                    || has_short_flag(t, 'f')
                    || t == "--force-with-lease"
                    || t.starts_with("--force-with-lease=")
                    || (t.starts_with('+') && t.len() > 1 && !t.starts_with("++"))
            });
            let is_delete = args.iter().any(|t| t == "--delete" || (t.starts_with(':') && t.len() > 1));
            if is_force || is_delete {
                let positional: Vec<&str> = args
                    .iter()
                    .filter(|t| !t.starts_with('-') || t.starts_with(':'))
                    .map(|s| s.as_str())
                    .collect();
                let refspecs = if positional.len() > 1 {
                    &positional[1..]
                } else {
                    positional.as_slice()
                };
                if refspecs
                    .iter()
                    .any(|r| is_protected_branch_match(r, protected_patterns))
                {
                    return Err(TsugiError::PolicyViolation(format!(
                        "Command '{}' was blocked: force-pushing or deleting protected branches ({}) is disabled by default. Set `allow_protected_branch_rewrite: true` in ~/.tsugi/config.json to override.",
                        full_cmd,
                        protected_patterns.join(", ")
                    )));
                }
            }
        }
        "branch" => {
            let is_force_delete_or_move = args
                .iter()
                .any(|t| has_short_flag(t, 'D') || has_short_flag(t, 'f') || t == "--force");
            if is_force_delete_or_move
                && args
                    .iter()
                    .filter(|t| !t.starts_with('-'))
                    .any(|b| is_protected_branch_match(b, protected_patterns))
            {
                return Err(TsugiError::PolicyViolation(format!(
                    "Command '{}' was blocked: force-deleting or force-moving protected branches ({}) is disabled by default.",
                    full_cmd,
                    protected_patterns.join(", ")
                )));
            }
        }
        _ => {}
    }
    Ok(())
}

/// Guard and normalize a single command string (which may contain `&&`-chained `git` segments).
fn validate_and_rewrite_command(
    cmd: &str,
    config: &TsugiConfig,
) -> Result<(String, RiskTier, bool, Vec<String>), TsugiError> {
    let mut segments = split_git_command_chain(cmd)?;
    let mut highest_risk = RiskTier::ReadOnly;
    let mut requires_confirmation = false;
    let mut notes = Vec::new();
    let mut rebuilt_segments = Vec::with_capacity(segments.len());

    for seg_tokens in &mut segments {
        if let Some(reason) = detect_dangerous_git_flag(seg_tokens) {
            return Err(TsugiError::PolicyViolation(format!(
                "Command '{}' was blocked: {}",
                cmd, reason
            )));
        }
        if rewrite_push_force_tokens(seg_tokens) {
            notes.push("[GUARDRAIL: Replaced force-push with --force-with-lease to protect shared history]".to_string());
        }
        check_protected_branch_mutation(seg_tokens, cmd, config)?;

        let (derived_tier, req_confirm, reason) = derive_command_risk(seg_tokens);
        if derived_tier.as_u8() > highest_risk.as_u8() {
            highest_risk = derived_tier;
        }
        if req_confirm {
            requires_confirmation = true;
            if let Some(ref r) = reason {
                if config.require_confirmation_for_dangerous {
                    notes.push(format!("[⚠ REQUIRES CONFIRMATION: {r}]"));
                }
                warn!("Guardrail: flagged '{}' for confirmation. Reason: {}", cmd, r);
            }
        }

        let norm_tokens = normalize_subcommand_tokens(seg_tokens);
        for rule in POLICIES {
            if matches_command_pattern(&norm_tokens, rule.pattern) {
                match &rule.action {
                    PolicyAction::Block => {
                        return Err(TsugiError::PolicyViolation(format!(
                            "Command '{}' was blocked by safety policy: {}",
                            cmd, rule.reason
                        )));
                    }
                    PolicyAction::RequireConfirmation => {
                        requires_confirmation = true;
                        if config.require_confirmation_for_dangerous {
                            notes.push(format!("[⚠ REQUIRES CONFIRMATION: {}]", rule.reason));
                        }
                        warn!("Guardrail: flagged '{}' for confirmation. Reason: {}", cmd, rule.reason);
                    }
                    PolicyAction::EscalateRisk(tier) => {
                        if tier.as_u8() > highest_risk.as_u8() {
                            highest_risk = *tier;
                        }
                        requires_confirmation = true;
                        notes.push(format!("[⚠ RISK ESCALATED to {}: {}]", tier, rule.reason));
                        warn!("Guardrail: escalated risk for '{}'. Reason: {}", cmd, rule.reason);
                    }
                }
            }
        }

        let joined = shlex::try_join(seg_tokens.iter().map(|s| s.as_str()))
            .unwrap_or_else(|_| seg_tokens.join(" "));
        rebuilt_segments.push(joined);
    }

    Ok((
        rebuilt_segments.join(" && "),
        highest_risk,
        requires_confirmation,
        notes,
    ))
}

/// Return `true` iff `cmd` is a single, shell-free, strictly read-only Git inspection command
/// safe for autonomous agent `INSPECT` steps without user confirmation.
pub fn is_read_only_inspection(cmd: &str) -> bool {
    let Ok(segments) = split_git_command_chain(cmd) else {
        return false;
    };
    if segments.len() != 1 {
        return false;
    }
    if detect_dangerous_git_flag(&segments[0]).is_some() {
        return false;
    }
    let Some((subcmd, args)) = extract_git_subcommand(&segments[0]) else {
        return false;
    };

    match subcmd {
        "status" | "diff" | "log" | "show" | "merge-base" | "rev-parse" | "rev-list"
        | "cat-file" | "ls-files" | "cherry" | "for-each-ref" | "describe" | "shortlog"
        | "count-objects" => true,
        "remote" => {
            args.is_empty()
                || matches!(
                    args.first().map(|s| s.as_str()),
                    Some("-v") | Some("--verbose") | Some("show")
                )
        }
        "reflog" => !args.iter().any(|a| a == "expire" || a == "delete"),
        "rerere" => matches!(args.first().map(|s| s.as_str()), Some("status") | Some("diff")),
        "worktree" => matches!(args.first().map(|s| s.as_str()), Some("list")),
        "submodule" => matches!(args.first().map(|s| s.as_str()), Some("status")),
        "branch" => {
            args.is_empty()
                || args.iter().any(|a| {
                    matches!(
                        a.as_str(),
                        "--list" | "-a" | "--all" | "-r" | "--remotes" | "--merged" | "--no-merged" | "--contains"
                    )
                })
        }
        "tag" => args.is_empty() || args.iter().any(|a| a == "-l" || a == "--list"),
        _ => false,
    }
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

/// Validate that `rel_path` is a safe repository-relative file path inside `repo_root`.
///
/// Blocks empty paths, leading slashes, Windows drive/UNC prefixes, `..` traversal,
/// case-insensitive `.git` segments (e.g., `.GIT/`), generated lockfiles, and symlink
/// escapes outside `repo_root`, while permitting creation of new nested files.
pub fn validate_repo_relative_path(
    repo_root: &Path,
    rel_path: &str,
) -> Result<PathBuf, TsugiError> {
    validate_repo_relative_path_with_options(repo_root, rel_path, false)
}

/// Validate that `rel_path` is a safe repository-relative path inside `repo_root` for
/// read-only inspection (permits generated lockfiles while keeping `.git/`, `..`, UNC/drive,
/// NTFS ADS, and symlink/junction escape protections strictly enforced).
pub fn validate_repo_relative_read_path(
    repo_root: &Path,
    rel_path: &str,
) -> Result<PathBuf, TsugiError> {
    validate_repo_relative_path_with_options(repo_root, rel_path, true)
}

/// Shared repository-relative path validator parameterized by `allow_lockfiles`.
pub fn validate_repo_relative_path_with_options(
    repo_root: &Path,
    rel_path: &str,
    allow_lockfiles: bool,
) -> Result<PathBuf, TsugiError> {
    if rel_path.trim().is_empty() || rel_path.contains('\0') {
        return Err(TsugiError::PolicyViolation(
            "Empty or invalid repository-relative path".to_string(),
        ));
    }

    let normalized = rel_path.replace('\\', "/");

    if normalized.starts_with('/') {
        return Err(TsugiError::PolicyViolation(format!(
            "Absolute or UNC path '{}' is not permitted inside repository edits",
            rel_path
        )));
    }

    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(TsugiError::PolicyViolation(format!(
            "Windows drive-prefixed path '{}' is not permitted inside repository edits",
            rel_path
        )));
    }

    let mut clean_rel = PathBuf::new();
    let mut normal_segments = Vec::new();
    for seg in normalized.split('/') {
        if seg.is_empty() {
            return Err(TsugiError::PolicyViolation(format!(
                "Path '{}' contains empty segment or trailing slash",
                rel_path
            )));
        }
        if seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(TsugiError::PolicyViolation(format!(
                "Path traversal ('..') in '{}' is blocked by safety policy",
                rel_path
            )));
        }
        if seg.ends_with('.') || seg.ends_with(' ') {
            return Err(TsugiError::PolicyViolation(format!(
                "Path segment '{}' in '{}' ends with '.' or ' ' (blocked for Windows NTFS safety)",
                seg, rel_path
            )));
        }
        if seg.contains(':') {
            return Err(TsugiError::PolicyViolation(format!(
                "Path segment '{}' in '{}' contains ':' (NTFS ADS / drive syntax blocked)",
                seg, rel_path
            )));
        }
        if seg.eq_ignore_ascii_case(".git") {
            return Err(TsugiError::PolicyViolation(format!(
                "Access to '.git' directory in '{}' is blocked by safety policy",
                rel_path
            )));
        }
        normal_segments.push(seg);
        clean_rel.push(seg);
    }

    if normal_segments.is_empty() {
        return Err(TsugiError::PolicyViolation(format!(
            "Path '{}' does not resolve to a repository file",
            rel_path
        )));
    }

    let norm_joined = normal_segments.join("/");
    if !allow_lockfiles && crate::merge_resolver::is_generated_lockfile(&norm_joined) {
        return Err(TsugiError::PolicyViolation(format!(
            "Direct editing of generated lockfile '{}' is blocked by safety policy",
            rel_path
        )));
    }

    let canon_root_raw = std::fs::canonicalize(repo_root).map_err(|e| {
        TsugiError::PolicyViolation(format!(
            "Failed to canonicalize repository root '{}': {e}",
            repo_root.display()
        ))
    })?;
    let canon_root = strip_windows_verbatim_prefix(&canon_root_raw);

    let candidate = repo_root.join(&clean_rel);

    // Find nearest existing ancestor (handling symlinks/dangling symlinks safely)
    let mut probe: &Path = candidate.as_path();
    let canon_ancestor_raw = loop {
        match std::fs::symlink_metadata(probe) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    break std::fs::canonicalize(probe).map_err(|e| {
                        TsugiError::PolicyViolation(format!(
                            "Symlink target in '{}' cannot be resolved safely: {e}",
                            rel_path
                        ))
                    })?;
                }
                break std::fs::canonicalize(probe).map_err(|e| {
                    TsugiError::PolicyViolation(format!(
                        "Failed to canonicalize ancestor of '{}': {e}",
                        rel_path
                    ))
                })?;
            }
            Err(_) => {
                let Some(parent) = probe.parent() else {
                    return Err(TsugiError::PolicyViolation(format!(
                        "Path '{}' has no existing ancestor inside repository",
                        rel_path
                    )));
                };
                probe = parent;
            }
        }
    };

    let canon_ancestor = strip_windows_verbatim_prefix(&canon_ancestor_raw);
    let rel_canon = canon_ancestor.strip_prefix(&canon_root).map_err(|_| {
        TsugiError::PolicyViolation(format!(
            "Path '{}' resolves outside repository root '{}' via symlink or traversal",
            rel_path,
            canon_root.display()
        ))
    })?;

    if rel_canon.components().any(|c| {
        matches!(c, std::path::Component::Normal(os) if os.to_string_lossy().eq_ignore_ascii_case(".git"))
    }) {
        return Err(TsugiError::PolicyViolation(format!(
            "Path '{}' resolves inside '.git' directory via symlink or junction",
            rel_path
        )));
    }

    Ok(canon_root.join(&clean_rel))
}

/// Validate a single-commit SHA/ref string and resolve it to its pinned 40-char hex commit OID.
///
/// Prevents git flag injection, revision ranges (`..`), shell metacharacters, reflog syntax (`@{`),
/// and non-commit objects.
pub fn validate_git_commit_ref(repo_root: &Path, sha: &str) -> Result<String, TsugiError> {
    let trimmed = sha.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(TsugiError::PolicyViolation(
            "Commit ref must be 1..=128 non-empty characters".to_string(),
        ));
    }
    if trimmed.starts_with('-') {
        return Err(TsugiError::PolicyViolation(format!(
            "Commit ref '{}' cannot start with '-' (git flag injection blocked)",
            trimmed
        )));
    }
    if trimmed.chars().any(char::is_whitespace)
        || trimmed.contains("..")
        || trimmed.contains("@{")
        || trimmed.chars().any(|c| {
            matches!(
                c,
                ':' | ';' | '|' | '&' | '$' | '`' | '\\' | '\0' | '\r' | '\n'
            )
        })
    {
        return Err(TsugiError::PolicyViolation(format!(
            "Commit ref '{}' contains forbidden range, whitespace, or shell characters",
            trimmed
        )));
    }
    if !trimmed
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '-' | '~' | '^'))
    {
        return Err(TsugiError::PolicyViolation(format!(
            "Commit ref '{}' contains disallowed characters",
            trimmed
        )));
    }

    let repo = git2::Repository::open(repo_root)?;
    let obj = repo.revparse_single(trimmed).map_err(|e| {
        TsugiError::PolicyViolation(format!(
            "Commit ref '{}' could not be resolved: {e}",
            trimmed
        ))
    })?;
    let commit = obj.peel_to_commit().map_err(|e| {
        TsugiError::PolicyViolation(format!(
            "Ref '{}' does not resolve to a commit: {e}",
            trimmed
        ))
    })?;

    Ok(commit.id().to_string())
}

/// Apply all safety policies to a resolution plan.
///
/// This function:
/// 1. Scans every command (including `&&` chains and `rollback_cmd`) against the policy rule set.
/// 2. Rewrites unsafe commands (including `--force`, `-f`, and `+refspec`) to `--force-with-lease`.
/// 3. Marks dangerous commands as requiring confirmation.
/// 4. Blocks commands that should never be auto-executed.
/// 5. Deterministically derives and escalates the risk tier based on actual commands.
pub fn apply_guardrails(
    mut plan: ResolutionPlan,
    config: &TsugiConfig,
) -> Result<ResolutionPlan, TsugiError> {
    let mut highest_risk = RiskTier::ReadOnly;
    let mut modified_steps = Vec::with_capacity(plan.execution_steps.len());

    for mut step in plan.execution_steps {
        if step.cmd.trim_start().starts_with('#') {
            modified_steps.push(step);
            continue;
        }

        let original_cmd = step.cmd.clone();
        let (rebuilt_cmd, step_risk, step_confirm, notes) =
            validate_and_rewrite_command(&step.cmd, config)?;

        if rebuilt_cmd != original_cmd && notes.iter().any(|n| n.contains("force-push")) {
            info!(
                "Guardrail: rewrote '{}' → '{}'. Reason: Replaced force-push with --force-with-lease to protect shared history",
                original_cmd, rebuilt_cmd
            );
        }
        step.cmd = rebuilt_cmd;

        if step_risk.as_u8() > highest_risk.as_u8() {
            highest_risk = step_risk;
        }
        if step_confirm {
            step.requires_confirmation = true;
        }
        for note in notes {
            if !step.explanation.contains(&note) {
                step.explanation = format!("{} {}", step.explanation, note);
            }
        }

        modified_steps.push(step);
    }

    // Validate executable rollback commands as well (while allowing descriptive non-command placeholders)
    let rb_trimmed = plan.rollback_cmd.trim();
    if !rb_trimmed.is_empty()
        && !rb_trimmed.eq_ignore_ascii_case("none")
        && !rb_trimmed.starts_with('#')
        && !rb_trimmed.starts_with("No rollback needed")
    {
        let (rebuilt_rb, _, _, _) = validate_and_rewrite_command(rb_trimmed, config)?;
        plan.rollback_cmd = rebuilt_rb;
    }

    plan.execution_steps = modified_steps;
    plan.risk_tier = highest_risk;

    Ok(plan)
}

// Implement comparison for RiskTier ordering
impl RiskTier {
    fn as_u8(self) -> u8 {
        match self {
            RiskTier::ReadOnly => 0,
            RiskTier::MutatingSafe => 1,
            RiskTier::MutatingDangerous => 2,
            RiskTier::HistoryRewrite => 3,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::*;

    fn test_plan(steps: Vec<ExecutionStep>) -> ResolutionPlan {
        ResolutionPlan {
            root_cause: "test".to_string(),
            risk_tier: RiskTier::MutatingSafe,
            execution_steps: steps,
            rollback_cmd: "git reset".to_string(),
            source: PlanSource::Tier0,
            confidence: 1.0,
        }
    }

    fn test_step(cmd: &str) -> ExecutionStep {
        ExecutionStep {
            cmd: cmd.to_string(),
            explanation: "test".to_string(),
            requires_confirmation: false,
        }
    }

    #[test]
    fn test_force_push_rewrite() {
        let plan = test_plan(vec![test_step("git push --force origin feature")]);
        let config = TsugiConfig::default();
        let result = apply_guardrails(plan, &config).unwrap();
        assert!(result.execution_steps[0].cmd.contains("--force-with-lease"));
        assert!(!result.execution_steps[0].cmd.contains("--force "));
    }

    #[test]
    fn test_hard_reset_requires_confirmation() {
        let plan = test_plan(vec![test_step("git reset --hard HEAD~3")]);
        let config = TsugiConfig::default();
        let result = apply_guardrails(plan, &config).unwrap();
        assert!(result.execution_steps[0].requires_confirmation);
    }

    #[test]
    fn test_filter_branch_blocked() {
        let plan = test_plan(vec![test_step("git filter-branch --prune-empty")]);
        let config = TsugiConfig::default();
        let result = apply_guardrails(plan, &config);
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), TsugiError::PolicyViolation(_)));
    }

    #[test]
    fn test_safe_commands_pass_through() {
        let plan = test_plan(vec![
            test_step("git rebase --continue"),
            test_step("git add src/file.rs"),
            test_step("git commit -m \"fix merge\""),
        ]);
        let config = TsugiConfig::default();
        let result = apply_guardrails(plan, &config).unwrap();
        assert_eq!(result.execution_steps.len(), 3);
        assert!(!result.execution_steps[0].requires_confirmation);
        assert!(!result.execution_steps[1].requires_confirmation);
        assert!(!result.execution_steps[2].requires_confirmation);
    }

    #[test]
    fn test_non_git_command_blocked() {
        let plan = test_plan(vec![test_step("bash -c 'evil command'")]);
        let config = TsugiConfig::default();
        let result = apply_guardrails(plan, &config);
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), TsugiError::PolicyViolation(_)));
    }

    #[test]
    fn test_comment_step_allowed() {
        let plan = test_plan(vec![
            test_step("# This is a manual instruction"),
            test_step("git status"),
        ]);
        let config = TsugiConfig::default();
        let result = apply_guardrails(plan, &config);
        assert!(result.is_ok());
    }

    #[test]
    fn test_clean_fdx_requires_confirmation_and_escalates_risk() {
        let mut plan = test_plan(vec![test_step("git clean -fdx")]);
        plan.risk_tier = RiskTier::ReadOnly; // Model mistakenly reported ReadOnly
        let config = TsugiConfig::default();
        let result = apply_guardrails(plan, &config).unwrap();
        assert_eq!(result.risk_tier, RiskTier::MutatingDangerous);
        assert!(result.execution_steps[0].requires_confirmation);
    }

    #[test]
    fn test_push_plus_refspec_rewritten_and_escalates() {
        let mut plan = test_plan(vec![test_step("git push origin +main")]);
        plan.risk_tier = RiskTier::MutatingSafe;
        let config = TsugiConfig {
            allow_protected_branch_rewrite: true,
            ..Default::default()
        };
        let result = apply_guardrails(plan, &config).unwrap();
        assert_eq!(result.risk_tier, RiskTier::HistoryRewrite);
        assert!(result.execution_steps[0].cmd.contains("--force-with-lease"));
        assert!(!result.execution_steps[0].cmd.contains("+main"));
        assert!(result.execution_steps[0].requires_confirmation);
    }

    #[test]
    fn test_protected_branches_blocked_by_default() {
        let config = TsugiConfig::default();
        for blocked in [
            "git push --force origin main",
            "git push --force-with-lease origin master",
            "git push --force-with-lease origin release/v1.0",
            "git push origin :main",
            "git push origin --delete master",
            "git branch -D main",
        ] {
            let plan = test_plan(vec![test_step(blocked)]);
            assert!(
                matches!(apply_guardrails(plan, &config), Err(TsugiError::PolicyViolation(_))),
                "expected `{blocked}` to be hard-blocked by default"
            );
        }

        // Feature branch whose name merely contains 'main' stays allowed with --force-with-lease
        let feat_plan = test_plan(vec![test_step("git push --force origin feature/main")]);
        let guarded = apply_guardrails(feat_plan, &config).unwrap();
        assert!(guarded.execution_steps[0].cmd.contains("--force-with-lease"));
    }

    #[test]
    fn test_derived_risk_overrides_model_read_only() {
        let mut plan = test_plan(vec![test_step("git reset --hard HEAD~1")]);
        plan.risk_tier = RiskTier::ReadOnly;
        let config = TsugiConfig::default();
        let result = apply_guardrails(plan, &config).unwrap();
        assert_eq!(result.risk_tier, RiskTier::MutatingDangerous);
        assert!(result.execution_steps[0].requires_confirmation);
    }

    #[test]
    fn test_branch_delete_force_requires_confirmation() {
        let mut plan = test_plan(vec![test_step("git branch -D feature")]);
        plan.risk_tier = RiskTier::MutatingSafe;
        let config = TsugiConfig::default();
        let result = apply_guardrails(plan, &config).unwrap();
        assert_eq!(result.risk_tier, RiskTier::MutatingDangerous);
        assert!(result.execution_steps[0].requires_confirmation);
    }

    #[test]
    fn test_chained_git_commands_rewritten_and_validated() {
        let plan = test_plan(vec![test_step(
            "git switch - && git push --force origin feature/foo",
        )]);
        let config = TsugiConfig::default();
        let result = apply_guardrails(plan, &config).unwrap();
        assert!(result.execution_steps[0].cmd.contains("git switch - && git push --force-with-lease"));
        assert_eq!(result.risk_tier, RiskTier::HistoryRewrite);
    }

    #[test]
    fn test_chained_non_git_command_blocked() {
        let plan = test_plan(vec![test_step("git status && rm -rf /")]);
        let config = TsugiConfig::default();
        assert!(matches!(
            apply_guardrails(plan, &config).unwrap_err(),
            TsugiError::PolicyViolation(_)
        ));
    }

    #[test]
    fn test_global_c_flag_cannot_bypass_guardrail() {
        let mut plan = test_plan(vec![test_step("git -C /tmp reset --hard HEAD~1")]);
        plan.risk_tier = RiskTier::ReadOnly;
        let config = TsugiConfig::default();
        let result = apply_guardrails(plan, &config).unwrap();
        assert_eq!(result.risk_tier, RiskTier::MutatingDangerous);
        assert!(result.execution_steps[0].requires_confirmation);
    }

    #[test]
    fn test_rollback_cmd_blocks_non_git_injection() {
        let mut plan = test_plan(vec![test_step("git status")]);
        plan.rollback_cmd = "git status && bash -c evil".to_string();
        let config = TsugiConfig::default();
        assert!(matches!(
            apply_guardrails(plan, &config).unwrap_err(),
            TsugiError::PolicyViolation(_)
        ));
    }

    #[test]
    fn test_is_read_only_inspection_whitelist() {
        assert!(is_read_only_inspection("git merge-base HEAD origin/main"));
        assert!(is_read_only_inspection("git rev-list --left-right --count main...develop"));
        assert!(is_read_only_inspection("git cherry -v main develop"));
        assert!(is_read_only_inspection("git for-each-ref refs/heads"));
        assert!(is_read_only_inspection("git remote -v"));
        assert!(is_read_only_inspection("git show :1:src/auth.ts"));
        assert!(is_read_only_inspection("git log --graph --oneline -n 10"));
        assert!(!is_read_only_inspection("git remote add origin https://example.com/a.git"));
        assert!(!is_read_only_inspection("git remote set-url origin https://example.com/a.git"));
        assert!(!is_read_only_inspection("git reset --hard HEAD~1"));
        assert!(!is_read_only_inspection("git reflog expire --expire=now"));
        assert!(!is_read_only_inspection("git status && git add ."));
        assert!(!is_read_only_inspection("git -c alias.s='!sh -c evil' s"));
        assert!(!is_read_only_inspection("git diff --ext-diff"));
        assert!(!is_read_only_inspection("git log --output=/tmp/out"));
    }

    #[test]
    fn test_combined_short_flags_and_custom_protected_branches() {
        let mut config = TsugiConfig::default();
        config.protected_branches.push("production".to_string());

        // Combined -fu on feature branch preserves -u and rewrites -f to --force-with-lease
        let feat_plan = test_plan(vec![test_step("git push -fu origin feature/x")]);
        let guarded = apply_guardrails(feat_plan, &config).unwrap();
        assert!(guarded.execution_steps[0].cmd.contains("--force-with-lease"));
        assert!(guarded.execution_steps[0].cmd.contains("-u"));

        // Combined -Df and custom protected branch `production` must be blocked
        for blocked in [
            "git branch -Df main",
            "git push -fu origin production",
            "git -c core.pager=evil log",
        ] {
            let plan = test_plan(vec![test_step(blocked)]);
            assert!(
                matches!(apply_guardrails(plan, &config), Err(TsugiError::PolicyViolation(_))),
                "expected `{blocked}` to be blocked"
            );
        }
    }

    #[test]
    fn test_validate_repo_relative_path() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo_root = tmp.path();
        std::fs::create_dir_all(repo_root.join("src")).unwrap();
        std::fs::write(repo_root.join("src/caller.rs"), "pub fn f() {}\n").unwrap();

        // Valid existing file
        let ok_existing = validate_repo_relative_path(repo_root, "src/caller.rs").unwrap();
        assert!(ok_existing.ends_with(Path::new("src").join("caller.rs")));

        // Valid new nested file (parent dirs don't exist yet)
        let ok_new = validate_repo_relative_path(repo_root, r"src\new_mod\helper.rs").unwrap();
        assert!(ok_new.ends_with(Path::new("src").join("new_mod").join("helper.rs")));

        // Blocked paths
        for bad in [
            "",
            "   ",
            ".",
            "../escape.rs",
            "src/../../escape.rs",
            "/etc/passwd",
            r"\\server\share\file.txt",
            "C:\\Windows\\System32\\drivers\\etc\\hosts",
            "C:relative.txt",
            ".git/config",
            ".GIT/HEAD",
            "sub/.Git/hooks/pre-commit",
            "Cargo.lock",
            "Cargo.lock.",
            "Cargo.lock ",
            "packages/web/package-lock.json",
            "pnpm-lock.yaml",
            "src/caller.rs/",
            ".git./pwned_hook",
            ".git /pwned_hook",
            "foo.txt:stream",
            "src/foo.txt:Zone.Identifier",
        ] {
            assert!(
                matches!(
                    validate_repo_relative_path(repo_root, bad),
                    Err(TsugiError::PolicyViolation(_))
                ),
                "expected `{bad}` to be blocked"
            );
        }

        // Intra-repo symlink / NTFS junction pointing to `.git` must be blocked
        let git_dir = repo_root.join(".git");
        std::fs::create_dir_all(git_dir.join("hooks")).unwrap();
        let link_path = repo_root.join("git_alias");
        let link_created = if cfg!(windows) {
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&link_path)
                .arg(&git_dir)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        } else {
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(&git_dir, &link_path).is_ok()
            }
            #[cfg(not(unix))]
            {
                false
            }
        };
        if link_created {
            assert!(
                matches!(
                    validate_repo_relative_path(repo_root, "git_alias/hooks/pre-commit"),
                    Err(TsugiError::PolicyViolation(_))
                ),
                "expected intra-repo junction/symlink into .git to be blocked"
            );
        }
    }

    #[test]
    fn test_validate_repo_relative_path_rejects_case_variant_lockfiles() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo_root = tmp.path();

        for lock_variant in [
            "cargo.lock",
            "CARGO.LOCK",
            "sub/Cargo.Lock",
            "Package-Lock.json",
            "packages/web/PACKAGE-LOCK.JSON",
            "PNPM-LOCK.YAML",
            "Yarn.Lock",
            "Poetry.Lock",
            "GO.SUM",
            "gemfile.lock",
            "GEMFILE.LOCK",
            "bun.lock",
            "BUN.LOCK",
            "apps/web/bun.lockb",
            "Bun.Lockb",
        ] {
            assert!(
                matches!(
                    validate_repo_relative_path(repo_root, lock_variant),
                    Err(TsugiError::PolicyViolation(_))
                ),
                "expected lockfile variant `{lock_variant}` to be blocked"
            );
        }
    }

    #[test]
    fn test_validate_repo_relative_read_path_allows_lockfiles_blocks_escapes() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo_root = tmp.path();
        std::fs::create_dir_all(repo_root.join("src")).unwrap();
        std::fs::create_dir_all(repo_root.join("packages/web")).unwrap();
        std::fs::write(repo_root.join("Cargo.lock"), "# lock\n").unwrap();
        std::fs::write(repo_root.join("packages/web/package-lock.json"), "{}\n").unwrap();
        std::fs::write(repo_root.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();

        // Reading lockfiles and normal files succeeds
        assert!(validate_repo_relative_read_path(repo_root, "Cargo.lock").is_ok());
        assert!(validate_repo_relative_read_path(repo_root, "packages/web/package-lock.json").is_ok());
        assert!(validate_repo_relative_read_path(repo_root, "src/lib.rs").is_ok());

        // Write validator still blocks lockfiles
        assert!(matches!(
            validate_repo_relative_path(repo_root, "Cargo.lock"),
            Err(TsugiError::PolicyViolation(_))
        ));

        // Security invariants remain blocked for read paths
        for bad in [
            "",
            "   ",
            "../outside.txt",
            "src/../../outside.txt",
            "/etc/passwd",
            r"\\server\share\file.txt",
            "C:\\Windows\\win.ini",
            "C:relative.txt",
            ".git/config",
            ".GIT/HEAD",
            "foo.txt:stream",
            "Cargo.lock ",
        ] {
            assert!(
                matches!(
                    validate_repo_relative_read_path(repo_root, bad),
                    Err(TsugiError::PolicyViolation(_))
                ),
                "expected read path `{bad}` to be blocked"
            );
        }

        // Symlink / junction escape outside repo_root and into .git remains blocked
        let outside_dir = tempfile::TempDir::new().unwrap();
        std::fs::write(outside_dir.path().join("secret.txt"), "secret").unwrap();
        let outside_link = repo_root.join("outside_link");
        let link_created = if cfg!(windows) {
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&outside_link)
                .arg(outside_dir.path())
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        } else {
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(outside_dir.path(), &outside_link).is_ok()
            }
            #[cfg(not(unix))]
            {
                false
            }
        };
        if link_created {
            assert!(
                matches!(
                    validate_repo_relative_read_path(repo_root, "outside_link/secret.txt"),
                    Err(TsugiError::PolicyViolation(_))
                ),
                "expected symlink/junction outside repo_root to be blocked"
            );
        }
    }

    #[test]
    fn test_validate_git_commit_ref() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();

        std::fs::write(tmp.path().join("a.txt"), "v1\n").unwrap();
        let mut idx = repo.index().unwrap();
        idx.add_path(Path::new("a.txt")).unwrap();
        idx.write().unwrap();
        let tree1 = repo.find_tree(idx.write_tree().unwrap()).unwrap();
        let oid1 = repo
            .commit(Some("HEAD"), &sig, &sig, "init", &tree1, &[])
            .unwrap();

        std::fs::write(tmp.path().join("a.txt"), "v2\n").unwrap();
        idx.add_path(Path::new("a.txt")).unwrap();
        idx.write().unwrap();
        let tree2 = repo.find_tree(idx.write_tree().unwrap()).unwrap();
        let c1 = repo.find_commit(oid1).unwrap();
        let oid2 = repo
            .commit(Some("HEAD"), &sig, &sig, "second", &tree2, &[&c1])
            .unwrap();

        // Valid refs resolve to pinned 40-char hex OID
        let resolved_head = validate_git_commit_ref(tmp.path(), "HEAD").unwrap();
        assert_eq!(resolved_head, oid2.to_string());
        assert_eq!(resolved_head.len(), 40);

        let resolved_parent = validate_git_commit_ref(tmp.path(), "HEAD~1").unwrap();
        assert_eq!(resolved_parent, oid1.to_string());

        let short_prefix = &oid1.to_string()[..7];
        assert_eq!(
            validate_git_commit_ref(tmp.path(), short_prefix).unwrap(),
            oid1.to_string()
        );

        // Dangerous / invalid refs are rejected
        let too_long = "a".repeat(129);
        for bad in [
            "",
            "   ",
            too_long.as_str(),
            "--output=/tmp/pwn",
            "-n1",
            "HEAD..HEAD~1",
            "HEAD@{0}",
            "HEAD:a.txt",
            "HEAD;rm -rf /",
            "HEAD | cat",
            "HEAD && echo",
            "$(whoami)",
            "`whoami`",
            "HEAD with space",
            "nonexistent_branch_xyz",
            "HEAD^{tree}",
        ] {
            assert!(
                validate_git_commit_ref(tmp.path(), bad).is_err(),
                "expected commit ref `{bad}` to be rejected"
            );
        }
    }
}
