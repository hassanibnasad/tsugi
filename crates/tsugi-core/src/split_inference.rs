//! # SLM-Powered Semantic Commit Splitter
//!
//! Uses local GGUF model inference constrained by GBNF grammar (`tsugi_split.gbnf`)
//! to cluster complex, intermingled working tree changes into logical Conventional Commits.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use tracing::{debug, info};

use crate::config;
use crate::engine::{ensure_grammar_content, format_chatml_prompt, query_llm_with_messages};
use crate::tier0_split::is_scratch_or_temp_file;
use crate::types::{ChangedFile, ProposedCommit, SplitCommitPlan, TsugiConfig, TsugiError};

const TSUGI_SPLIT_GBNF: &str = include_str!("../../../grammars/tsugi_split.gbnf");
const SPLIT_SYSTEM_PROMPT: &str = "You are tsugi (次), an expert Git assistant. Your task is to inspect uncommitted changes and cluster them into atomic, cohesive Conventional Commits (feat, fix, docs, test, refactor, chore, style, perf, ci).\nOutput strictly conforms to the JSON schema with summary and commits array.";
const MAX_SUBJECT_CHARS: usize = 88;

/// Default path for the split GBNF grammar file.
pub fn default_split_grammar_path() -> PathBuf {
    config::config_dir().join("tsugi_split.gbnf")
}

/// Ensure the split GBNF grammar file exists on disk.
pub fn ensure_split_grammar_file(path: &Path) -> Result<(), TsugiError> {
    ensure_grammar_content(path, TSUGI_SPLIT_GBNF)
}

/// Cluster changed files using the local SLM (warm llama-server, OpenAI endpoint, or llama-cli)
/// with GBNF grammar constraints.
pub fn split_with_llm(
    files: &[ChangedFile],
    config: &TsugiConfig,
) -> Result<SplitCommitPlan, TsugiError> {
    let user_prompt = build_split_user_prompt(files);
    let chatml_prompt = format_chatml_prompt(SPLIT_SYSTEM_PROMPT, &user_prompt);
    debug!("Split prompt:\n{}", chatml_prompt);

    let (raw_output, _tier) = query_llm_with_messages(
        SPLIT_SYSTEM_PROMPT,
        &user_prompt,
        &chatml_prompt,
        Some(("tsugi_split.gbnf", TSUGI_SPLIT_GBNF)),
        config.max_generation_tokens.max(768),
        config,
    )?;

    debug!("Raw split output: {}", raw_output);

    let mut plan = parse_split_json(&raw_output)?;
    normalize_split_plan(&mut plan, files);

    info!(
        "Split inference complete: {} commits produced, {} unassigned files",
        plan.commits.len(),
        plan.unassigned_files.len()
    );

    Ok(plan)
}

fn build_split_user_prompt(files: &[ChangedFile]) -> String {
    const MAX_FILES: usize = 30;
    const MAX_PROMPT_CHARS: usize = 3600;
    const EXAMPLE: &str = "\nExample format (illustrating compact multi-file grouping only):\n\
        {\"summary\":\"Split auth refactor and docs updates\",\"commits\":[{\"commit_type\":\"feat\",\"scope\":\"auth\",\"message\":\"feat(auth): add token validation and session guards\",\"explanation\":\"Group related authentication code changes together\",\"files\":[\"src/auth.rs\",\"src/session.rs\"]},{\"commit_type\":\"docs\",\"scope\":null,\"message\":\"docs: update authentication setup guide\",\"explanation\":\"Document new auth configuration\",\"files\":[\"README.md\"]}]}\n";
    const RULES: &str = "\nRules:\n\
         - Cluster the actual files above into 2-4 multi-file commits by feature or layer (do NOT create a separate 1-file commit for every file).\n\
         - Every entry in `files` must match one of the actual changed files above verbatim, and each real file should appear in only one commit.\n\
         - Write a descriptive Conventional Commit `message` (`<type>(<scope>): <imperative summary>`, <= 88 chars) based on the diffs; do not invent issue numbers.\n\
         - Output compact single-line JSON with a short 1-sentence `summary` and 1-sentence `explanation` (<15 words) per commit.\n\
         - Leave scratch, log, or local env files (such as `*.log`, `*.tmp`, `.env.local`) out of `commits`.\n";

    let mut prompt = String::from("Cluster these changed files into logical, atomic commits:\n\n");
    let capped_files: Vec<&ChangedFile> = files.iter().take(MAX_FILES).collect();

    // Reserve enough budget so all file paths appear even when diffs are large
    let header_estimate: usize = capped_files.iter().map(|f| f.path.len() + 36).sum();
    let mut preview_budget = MAX_PROMPT_CHARS
        .saturating_sub(prompt.len() + header_estimate + EXAMPLE.len() + RULES.len());

    let mut included = 0usize;
    for f in &capped_files {
        let mut entry = format!(
            "- file: \"{}\" ({}, +{}, -{})\n",
            f.path, f.status, f.additions, f.deletions
        );
        if capped_files.len() <= 20 && preview_budget > 80 {
            let preview_lines: Vec<&str> = f
                .diff_preview
                .lines()
                .filter(|l| !matches!(l.trim(), "+" | "-" | ""))
                .take(2)
                .collect();
            if !preview_lines.is_empty() {
                let mut preview_block = String::from("  diff preview:\n");
                for line in preview_lines {
                    let clipped: String = line.chars().take(90).collect();
                    preview_block.push_str(&format!("    {clipped}\n"));
                }
                if preview_block.len() <= preview_budget {
                    preview_budget -= preview_block.len();
                    entry.push_str(&preview_block);
                }
            }
        }
        if prompt.len() + entry.len() + EXAMPLE.len() + RULES.len() > MAX_PROMPT_CHARS
            && included > 0
        {
            break;
        }
        prompt.push_str(&entry);
        included += 1;
    }

    if files.len() > included {
        prompt.push_str(&format!(
            "\n({} additional changed files omitted for context budget)\n",
            files.len() - included
        ));
    }

    prompt.push_str(RULES);
    prompt.push_str(EXAMPLE);
    prompt
}

/// Construct prompt for the LLM to cluster changed files.
pub fn build_split_prompt(files: &[ChangedFile]) -> String {
    format_chatml_prompt(SPLIT_SYSTEM_PROMPT, &build_split_user_prompt(files))
}

/// Normalize an LLM-produced `SplitCommitPlan`: filter invalid/duplicate/scratch
/// file paths, enforce Conventional Commit subject prefixes and <=72-char headers,
/// and populate `unassigned_files` deterministically.
pub fn normalize_split_plan(plan: &mut SplitCommitPlan, files: &[ChangedFile]) {
    let all_original_paths: HashSet<String> = files.iter().map(|f| f.path.clone()).collect();
    let has_non_scratch = files.iter().any(|f| !is_scratch_or_temp_file(&f.path));
    let mut assigned_paths: HashSet<String> = HashSet::new();

    for commit in &mut plan.commits {
        commit.files.retain(|f| {
            all_original_paths.contains(f)
                && (!has_non_scratch || !is_scratch_or_temp_file(f))
                && assigned_paths.insert(f.clone())
        });
        normalize_commit_subject(commit);
    }

    plan.commits.retain(|c| !c.files.is_empty());

    let mut unassigned: Vec<String> = all_original_paths
        .difference(&assigned_paths)
        .cloned()
        .collect();
    unassigned.sort();
    plan.unassigned_files = unassigned;
}

fn normalize_commit_subject(commit: &mut ProposedCommit) {
    let collapsed: String = commit
        .message
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let original_msg = collapsed.clone();

    let mut normalized = if has_conventional_prefix(&collapsed) {
        collapsed
    } else {
        let prefix = match commit
            .scope
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(scope) => format!("{}({scope}): ", commit.commit_type),
            None => format!("{}: ", commit.commit_type),
        };
        let body = lowercase_leading_word(&collapsed);
        format!("{prefix}{body}")
    };

    if normalized.chars().count() > MAX_SUBJECT_CHARS {
        if commit.explanation.trim().is_empty() || commit.explanation.trim() == original_msg {
            commit.explanation = original_msg;
        }
        normalized = clip_subject_line(&normalized, MAX_SUBJECT_CHARS);
    }

    commit.message = normalized;
}

fn has_conventional_prefix(msg: &str) -> bool {
    const VALID_TYPES: &[&str] = &[
        "feat", "fix", "docs", "test", "refactor", "chore", "style", "perf", "ci",
    ];
    let Some(colon_idx) = msg.find(':') else {
        return false;
    };
    let header = &msg[..colon_idx];
    if !msg[colon_idx + 1..].starts_with(' ') {
        return false;
    }
    if let Some(open_paren) = header.find('(') {
        if !header.ends_with(')') || open_paren + 1 >= header.len() - 1 {
            return false;
        }
        let ty = &header[..open_paren];
        let scope = &header[open_paren + 1..header.len() - 1];
        VALID_TYPES.contains(&ty) && !scope.contains('(') && !scope.contains(')')
    } else {
        VALID_TYPES.contains(&header)
    }
}

fn lowercase_leading_word(text: &str) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let second = chars.clone().next();
    if first.is_ascii_uppercase() && second.is_some_and(|c| c.is_ascii_lowercase()) {
        let mut out = first.to_lowercase().to_string();
        out.push_str(chars.as_str());
        out
    } else {
        text.to_string()
    }
}

fn clip_subject_line(msg: &str, max_chars: usize) -> String {
    let body_start = msg.find(": ").map(|i| i + 2).unwrap_or(0);
    let prefix = &msg[..body_start];
    let body = &msg[body_start..];

    // Prefer stopping at the end of the first sentence if one exists
    let first_sentence = body
        .split(". ")
        .next()
        .unwrap_or(body)
        .trim_end_matches('.')
        .trim();
    let candidate = format!("{prefix}{first_sentence}");
    if candidate.chars().count() <= max_chars {
        return candidate;
    }

    let budget = max_chars.saturating_sub(3);
    let clipped_prefix: String = candidate.chars().take(budget).collect();
    if clipped_prefix.len() > prefix.len() {
        if let Some(last_space) = clipped_prefix.rfind(' ') {
            if last_space > prefix.len() {
                return format!("{}...", &clipped_prefix[..last_space]);
            }
        }
    }
    format!("{clipped_prefix}...")
}

/// Parse raw JSON from LLM into a `SplitCommitPlan`.
pub fn parse_split_json(raw: &str) -> Result<SplitCommitPlan, TsugiError> {
    let trimmed = raw.trim();
    let json_str = if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) {
        &trimmed[start..=end]
    } else {
        trimmed
    };

    serde_json::from_str(json_str).map_err(|e| {
        TsugiError::InferenceError(format!(
            "Failed to parse split plan JSON: {e}\nRaw output: {raw}"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::FileDeltaStatus;

    #[test]
    fn test_parse_split_json_clean() {
        let raw = r#"{
            "summary": "Split into 2 commits",
            "commits": [
                {
                    "commit_type": "feat",
                    "scope": "core",
                    "message": "feat(core): add snapshot support",
                    "explanation": "Core engine modifications",
                    "files": ["crates/tsugi-core/src/safety_vault.rs"]
                },
                {
                    "commit_type": "docs",
                    "scope": null,
                    "message": "docs: update readme",
                    "explanation": "Documentation updates",
                    "files": ["README.md"]
                }
            ]
        }"#;

        let plan = parse_split_json(raw).expect("should parse");
        assert_eq!(plan.commits.len(), 2);
        assert_eq!(plan.commits[0].commit_type, "feat");
        assert_eq!(plan.commits[0].scope.as_deref(), Some("core"));
        assert_eq!(plan.commits[1].commit_type, "docs");
    }

    #[test]
    fn test_build_split_prompt() {
        let files = vec![ChangedFile {
            path: "src/lib.rs".to_string(),
            status: FileDeltaStatus::Modified,
            additions: 5,
            deletions: 1,
            diff_preview: "+fn new()".to_string(),
        }];

        let prompt = build_split_prompt(&files);
        assert!(prompt.contains("src/lib.rs"));
        assert!(prompt.contains("+fn new()"));
        assert!(prompt.contains("<= 88 chars"));
        assert!(prompt.contains("Cluster the actual files above"));
        assert!(prompt.contains("Example format"));
    }

    #[test]
    fn test_normalize_split_plan_prefixes_clips_and_dedups() {
        let files = vec![
            ChangedFile {
                path: "crates/tsugi-cli/src/setup.rs".to_string(),
                status: FileDeltaStatus::Modified,
                additions: 10,
                deletions: 2,
                diff_preview: String::new(),
            },
            ChangedFile {
                path: "README.md".to_string(),
                status: FileDeltaStatus::Modified,
                additions: 4,
                deletions: 1,
                diff_preview: String::new(),
            },
            ChangedFile {
                path: "excalidraw.log".to_string(),
                status: FileDeltaStatus::Untracked,
                additions: 20,
                deletions: 0,
                diff_preview: String::new(),
            },
        ];

        let mut plan = SplitCommitPlan {
            summary: "Test".to_string(),
            commits: vec![
                ProposedCommit {
                    commit_type: "feat".to_string(),
                    scope: Some("cli".to_string()),
                    message: "Update setup to use fine-tuned tsugi-1.5b GGUF instead of stock model. Also remove old fallback paths and extra logging.".to_string(),
                    explanation: String::new(),
                    files: vec![
                        "crates/tsugi-cli/src/setup.rs".to_string(),
                        "excalidraw.log".to_string(),
                    ],
                },
                ProposedCommit {
                    commit_type: "docs".to_string(),
                    scope: None,
                    message: "docs: update README setup guide".to_string(),
                    explanation: "Updated documentation".to_string(),
                    files: vec![
                        "crates/tsugi-cli/src/setup.rs".to_string(), // duplicate should be dropped
                        "README.md".to_string(),
                    ],
                },
            ],
            unassigned_files: Vec::new(),
        };

        normalize_split_plan(&mut plan, &files);

        assert_eq!(plan.commits.len(), 2);
        assert!(plan.commits[0].message.starts_with("feat(cli): update setup"));
        assert!(plan.commits[0].message.chars().count() <= MAX_SUBJECT_CHARS);
        assert!(plan.commits[0].explanation.contains("remove old fallback paths"));
        assert_eq!(plan.commits[0].files, vec!["crates/tsugi-cli/src/setup.rs"]);
        assert_eq!(plan.commits[1].message, "docs: update README setup guide");
        assert_eq!(plan.commits[1].files, vec!["README.md"]);
        assert_eq!(plan.unassigned_files, vec!["excalidraw.log"]);
    }
}
