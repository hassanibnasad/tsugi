//! # SLM-Powered Semantic Commit Splitter
//!
//! Uses local GGUF model inference constrained by GBNF grammar (`tsugi_split.gbnf`)
//! to cluster complex, intermingled working tree changes into logical Conventional Commits.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use tracing::{debug, info, warn};

use crate::config;
use crate::engine::{
    empty_probe_state, ensure_grammar_content, format_chatml_prompt, is_local_1_5b_ready,
    query_local_1_5b_with_messages,
};
use crate::tier0_split::is_scratch_or_temp_file;
use crate::types::{
    ChangedFile, EscalatedEndpoint, EscalationTaskKind, InferenceRoute, ProposedCommit,
    SplitCommitPlan, TsugiConfig, TsugiError, resolve_inference_budgets,
};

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

/// Cluster changed files using either the configured escalated backend (expanded context,
/// no ChatML/GBNF) or the local 1.5B SLM (compact prompt + GBNF grammar constraints).
pub fn split_with_llm(
    files: &[ChangedFile],
    config: &TsugiConfig,
) -> Result<SplitCommitPlan, TsugiError> {
    let probe_state = empty_probe_state();
    match crate::backend_client::select_inference_route(
        EscalationTaskKind::SplitOrExplain,
        &probe_state,
        config,
    ) {
        InferenceRoute::Escalated(endpoint) => {
            match split_with_escalated_endpoint(files, &endpoint, config) {
                Ok(plan) => return Ok(plan),
                Err(e) => {
                    if config.escalation_fallback_to_local && is_local_1_5b_ready(config) {
                        warn!("Escalated split inference failed ({e}); falling back to local 1.5B");
                    } else {
                        return Err(e);
                    }
                }
            }
        }
        InferenceRoute::Local1_5B => {}
    }

    split_with_local_1_5b(files, config)
}

fn split_with_escalated_endpoint(
    files: &[ChangedFile],
    endpoint: &EscalatedEndpoint,
    config: &TsugiConfig,
) -> Result<SplitCommitPlan, TsugiError> {
    let route = InferenceRoute::Escalated(endpoint.clone());
    let budgets = resolve_inference_budgets(&route, config);
    let user_prompt = build_split_user_prompt_with_budget(
        files,
        budgets.split_max_files,
        budgets.split_prompt_char_limit,
        budgets.split_preview_lines,
    );
    debug!("Escalated split prompt ({} chars)", user_prompt.len());

    let raw_output = crate::backend_client::query_plain_completion(
        endpoint,
        SPLIT_SYSTEM_PROMPT,
        &user_prompt,
        budgets.split_generation_tokens,
        config,
    )?;

    debug!("Raw escalated split output: {}", raw_output);
    let mut plan = parse_split_json(&raw_output)?;
    normalize_split_plan(&mut plan, files);

    let missing_after_pass1 = collect_unassigned_non_scratch(&plan, files);
    if !missing_after_pass1.is_empty() && !plan.commits.is_empty() {
        let retry_user_prompt = build_split_user_prompt_with_budget(
            &missing_after_pass1,
            budgets.split_max_files,
            budgets.split_prompt_char_limit,
            budgets.split_preview_lines,
        );
        debug!(
            "Retrying escalated split inference for {} omitted non-scratch file(s)",
            missing_after_pass1.len()
        );
        if let Ok(retry_raw) = crate::backend_client::query_plain_completion(
            endpoint,
            SPLIT_SYSTEM_PROMPT,
            &retry_user_prompt,
            budgets.split_generation_tokens,
            config,
        ) && let Ok(mut retry_plan) = parse_split_json(&retry_raw)
        {
            normalize_split_plan(&mut retry_plan, &missing_after_pass1);
            plan.commits.extend(retry_plan.commits);
            normalize_split_plan(&mut plan, files);
        }
    }

    reconcile_unassigned_non_scratch(&mut plan, files);

    info!(
        "Escalated split inference complete: {} commits produced, {} unassigned files",
        plan.commits.len(),
        plan.unassigned_files.len()
    );

    Ok(plan)
}

fn split_with_local_1_5b(
    files: &[ChangedFile],
    config: &TsugiConfig,
) -> Result<SplitCommitPlan, TsugiError> {
    let budgets = resolve_inference_budgets(&InferenceRoute::Local1_5B, config);
    let user_prompt = build_split_user_prompt_with_budget(
        files,
        budgets.split_max_files,
        budgets.split_prompt_char_limit,
        budgets.split_preview_lines,
    );
    let chatml_prompt = format_chatml_prompt(SPLIT_SYSTEM_PROMPT, &user_prompt);
    debug!("Split prompt:\n{}", chatml_prompt);

    let (raw_output, _tier) = query_local_1_5b_with_messages(
        &chatml_prompt,
        Some(("tsugi_split.gbnf", TSUGI_SPLIT_GBNF)),
        budgets.split_generation_tokens,
        config,
    )?;

    debug!("Raw split output: {}", raw_output);

    let mut plan = parse_split_json(&raw_output)?;
    normalize_split_plan(&mut plan, files);

    // Retry once with just omitted non-scratch files so the SLM can assign semantic
    // messages to files missed due to output truncation or few-shot anchoring.
    let missing_after_pass1 = collect_unassigned_non_scratch(&plan, files);
    if !missing_after_pass1.is_empty() && !plan.commits.is_empty() {
        let retry_user_prompt = build_split_user_prompt_with_budget(
            &missing_after_pass1,
            budgets.split_max_files,
            budgets.split_prompt_char_limit,
            budgets.split_preview_lines,
        );
        let retry_chatml = format_chatml_prompt(SPLIT_SYSTEM_PROMPT, &retry_user_prompt);
        debug!(
            "Retrying split inference for {} omitted non-scratch file(s)",
            missing_after_pass1.len()
        );
        if let Ok((retry_raw, _)) = query_local_1_5b_with_messages(
            &retry_chatml,
            Some(("tsugi_split.gbnf", TSUGI_SPLIT_GBNF)),
            budgets.split_generation_tokens,
            config,
        )
            && let Ok(mut retry_plan) = parse_split_json(&retry_raw) {
                normalize_split_plan(&mut retry_plan, &missing_after_pass1);
                plan.commits.extend(retry_plan.commits);
                normalize_split_plan(&mut plan, files);
            }
    }

    reconcile_unassigned_non_scratch(&mut plan, files);

    info!(
        "Split inference complete: {} commits produced, {} unassigned files",
        plan.commits.len(),
        plan.unassigned_files.len()
    );

    Ok(plan)
}

fn build_split_user_prompt(files: &[ChangedFile]) -> String {
    build_split_user_prompt_with_budget(files, 30, 3600, 2)
}

fn build_split_user_prompt_with_budget(
    files: &[ChangedFile],
    max_files: usize,
    max_prompt_chars: usize,
    preview_line_cap: usize,
) -> String {
    const EXAMPLE: &str = "\nExample format (illustrating compact multi-file grouping only):\n\
        {\"summary\":\"Split auth refactor and docs updates\",\"commits\":[{\"commit_type\":\"feat\",\"scope\":\"auth\",\"message\":\"feat(auth): add token validation and session guards\",\"explanation\":\"Group related authentication code changes together\",\"files\":[\"src/auth.rs\",\"src/session.rs\"]},{\"commit_type\":\"docs\",\"scope\":null,\"message\":\"docs: update authentication setup guide\",\"explanation\":\"Document new auth configuration\",\"files\":[\"README.md\"]}]}\n";
    let non_scratch_count = files
        .iter()
        .take(max_files)
        .filter(|f| !is_scratch_or_temp_file(&f.path))
        .count();
    let rules = format!(
        "\nRules:\n\
         - Cluster the actual files above (all {non_scratch_count} non-scratch files) into cohesive multi-file commits by feature or layer (do NOT create a separate 1-file commit for every file).\n\
         - EVERY non-scratch file above MUST appear verbatim in `files` of exactly one commit (0 source, test, config, grammar, or doc files omitted).\n\
         - Write a descriptive Conventional Commit `message` (`<type>(<scope>): <imperative summary>`, <= 88 chars) based on the diffs; do not invent issue numbers.\n\
         - Output compact single-line JSON with a short 1-sentence `summary` and 1-sentence `explanation` (<15 words) per commit.\n\
         - Leave only scratch, log, or local env files (such as `*.log`, `*.tmp`, `.env.local`) out of `commits`.\n"
    );

    let mut prompt = String::from("Cluster these changed files into logical, atomic commits:\n\n");
    let capped_files: Vec<&ChangedFile> = files.iter().take(max_files).collect();

    // Reserve enough budget so all file paths appear even when diffs are large
    let header_estimate: usize = capped_files.iter().map(|f| f.path.len() + 36).sum();
    let mut preview_budget = max_prompt_chars
        .saturating_sub(prompt.len() + header_estimate + EXAMPLE.len() + rules.len());

    let mut included = 0usize;
    for f in &capped_files {
        let mut entry = format!(
            "- file: \"{}\" ({}, +{}, -{})\n",
            f.path, f.status, f.additions, f.deletions
        );
        if (capped_files.len() <= 20 || max_prompt_chars > 4000) && preview_budget > 80 {
            let preview_lines: Vec<&str> = f
                .diff_preview
                .lines()
                .filter(|l| !matches!(l.trim(), "+" | "-" | ""))
                .take(preview_line_cap)
                .collect();
            if !preview_lines.is_empty() {
                let mut preview_block = String::from("  diff preview:\n");
                for line in preview_lines {
                    let clipped: String = line.chars().take(120).collect();
                    preview_block.push_str(&format!("    {clipped}\n"));
                }
                if preview_block.len() <= preview_budget {
                    preview_budget -= preview_block.len();
                    entry.push_str(&preview_block);
                }
            }
        }
        if prompt.len() + entry.len() + EXAMPLE.len() + rules.len() > max_prompt_chars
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

    prompt.push_str(&rules);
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

fn collect_unassigned_non_scratch(
    plan: &SplitCommitPlan,
    files: &[ChangedFile],
) -> Vec<ChangedFile> {
    let unassigned_set: HashSet<&str> = plan.unassigned_files.iter().map(String::as_str).collect();
    files
        .iter()
        .filter(|f| unassigned_set.contains(f.path.as_str()) && !is_scratch_or_temp_file(&f.path))
        .cloned()
        .collect()
}

/// Ensure every non-scratch changed file in `files` is assigned to a commit in `plan`.
/// Any real files omitted by the SLM are deterministically grouped via `tier0_split`,
/// leaving only scratch/log/local-env files in `plan.unassigned_files`.
pub fn reconcile_unassigned_non_scratch(plan: &mut SplitCommitPlan, files: &[ChangedFile]) {
    normalize_split_plan(plan, files);
    let had_llm_commits = !plan.commits.is_empty();
    let missing = collect_unassigned_non_scratch(plan, files);
    if missing.is_empty() {
        return;
    }

    let (extra_commits, _) = crate::tier0_split::partition_remainder_files(&missing);
    plan.commits.extend(extra_commits);
    normalize_split_plan(plan, files);

    if (!had_llm_commits || plan.summary.trim().is_empty()) && !plan.commits.is_empty() {
        plan.summary = format!(
            "Deterministically partitioned into {} atomic commits",
            plan.commits.len()
        );
    }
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
    if clipped_prefix.len() > prefix.len()
        && let Some(last_space) = clipped_prefix.rfind(' ')
            && last_space > prefix.len() {
                return format!("{}...", &clipped_prefix[..last_space]);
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
        assert!(
            plan.commits[0]
                .message
                .starts_with("feat(cli): update setup")
        );
        assert!(plan.commits[0].message.chars().count() <= MAX_SUBJECT_CHARS);
        assert!(
            plan.commits[0]
                .explanation
                .contains("remove old fallback paths")
        );
        assert_eq!(plan.commits[0].files, vec!["crates/tsugi-cli/src/setup.rs"]);
        assert_eq!(plan.commits[1].message, "docs: update README setup guide");
        assert_eq!(plan.commits[1].files, vec!["README.md"]);
        assert_eq!(plan.unassigned_files, vec!["excalidraw.log"]);
    }

    #[test]
    fn test_reconcile_unassigned_non_scratch_clusters_omitted_files_and_keeps_scratch() {
        let changed = vec![
            ("crates/tsugi-cli/src/lib.rs", FileDeltaStatus::Modified),
            (
                "crates/tsugi-cli/src/spinner.rs",
                FileDeltaStatus::Untracked,
            ),
            (
                "crates/tsugi-cli/src/split_ui.rs",
                FileDeltaStatus::Modified,
            ),
            ("crates/tsugi-core/src/engine.rs", FileDeltaStatus::Modified),
            (
                "crates/tsugi-core/src/coordinator.rs",
                FileDeltaStatus::Modified,
            ),
            ("grammars/tsugi_split.gbnf", FileDeltaStatus::Modified),
            ("excalidraw.log", FileDeltaStatus::Untracked),
        ]
        .into_iter()
        .map(|(path, status)| ChangedFile {
            path: path.to_string(),
            status,
            additions: 10,
            deletions: 2,
            diff_preview: String::new(),
        })
        .collect::<Vec<_>>();

        // Simulate partial LLM plan covering only lib.rs and spinner.rs
        let mut plan = SplitCommitPlan {
            summary: "Refactor CLI spinner".to_string(),
            commits: vec![ProposedCommit {
                commit_type: "refactor".to_string(),
                scope: Some("cli".to_string()),
                message: "refactor(cli): extract spinner utility".to_string(),
                explanation: "Extract terminal spinner helper".to_string(),
                files: vec![
                    "crates/tsugi-cli/src/lib.rs".to_string(),
                    "crates/tsugi-cli/src/spinner.rs".to_string(),
                ],
            }],
            unassigned_files: Vec::new(),
        };

        reconcile_unassigned_non_scratch(&mut plan, &changed);

        let committed: HashSet<String> = plan
            .commits
            .iter()
            .flat_map(|c| c.files.iter().cloned())
            .collect();
        for f in &changed {
            if f.path == "excalidraw.log" {
                assert!(!committed.contains(&f.path));
            } else {
                assert!(
                    committed.contains(&f.path),
                    "Expected {} to be committed",
                    f.path
                );
            }
        }
        assert_eq!(plan.unassigned_files, vec!["excalidraw.log"]);

        // If all LLM commits were invalid/hallucinated, stale summary is replaced accurately
        let mut stale_plan = SplitCommitPlan {
            summary: "Hallucinated summary for nonexistent files".to_string(),
            commits: vec![ProposedCommit {
                commit_type: "feat".to_string(),
                scope: None,
                message: "feat: hallucinated commit".to_string(),
                explanation: "Does not match changed files".to_string(),
                files: vec!["src/does_not_exist.rs".to_string()],
            }],
            unassigned_files: Vec::new(),
        };
        reconcile_unassigned_non_scratch(&mut stale_plan, &changed);
        assert!(
            stale_plan
                .summary
                .starts_with("Deterministically partitioned into")
        );
        assert_eq!(stale_plan.unassigned_files, vec!["excalidraw.log"]);
    }

    #[test]
    fn test_split_with_llm_escalated_respects_context_tokens_budget() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        let files: Vec<ChangedFile> = (0..25)
            .map(|i| ChangedFile {
                path: format!("src/feature_{i}.rs"),
                status: FileDeltaStatus::Modified,
                additions: 20,
                deletions: 5,
                diff_preview: (0..20)
                    .map(|l| format!("+let line_{i}_{l} = \"{}\";", "A".repeat(80)))
                    .collect::<Vec<_>>()
                    .join("\n"),
            })
            .collect();

        let all_paths: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
        let split_resp = serde_json::json!({
            "choices": [{
                "message": {
                    "content": serde_json::json!({
                        "summary": "All feature modules",
                        "commits": [{
                            "commit_type": "feat",
                            "scope": "core",
                            "message": "feat(core): update feature modules",
                            "explanation": "Group feature changes",
                            "files": all_paths
                        }]
                    }).to_string()
                }
            }]
        })
        .to_string();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let resp_clone = split_resp.clone();
        let handle = std::thread::spawn(move || {
            let mut prompts = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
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
                prompts.push(
                    val["messages"][1]["content"]
                        .as_str()
                        .unwrap_or("")
                        .to_string(),
                );
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_clone.len(),
                    resp_clone
                );
                stream.write_all(http_resp.as_bytes()).unwrap();
                stream.flush().unwrap();
            }
            prompts
        });

        let cfg_small = TsugiConfig {
            openai_api_base: Some(format!("http://{addr}/v1")),
            escalated_context_tokens: 8192,
            ..Default::default()
        };
        split_with_llm(&files, &cfg_small).expect("8192 split should succeed");

        let cfg_large = TsugiConfig {
            openai_api_base: Some(format!("http://{addr}/v1")),
            escalated_context_tokens: 32768,
            ..Default::default()
        };
        split_with_llm(&files, &cfg_large).expect("32768 split should succeed");

        let prompts = handle.join().unwrap();
        assert_eq!(prompts.len(), 2);
        assert!(
            prompts[0].len() <= 8192 * 7 / 8,
            "Expected prompt <= {}, got {}",
            8192 * 7 / 8,
            prompts[0].len()
        );
        assert!(
            prompts[1].len() > 8192 * 7 / 8 && prompts[1].len() <= 32768 * 7 / 8,
            "Expected prompt in ({}, {}], got {}",
            8192 * 7 / 8,
            32768 * 7 / 8,
            prompts[1].len()
        );
    }

    #[test]
    fn test_split_with_local_1_5b_scales_for_stronger_local_vs_default() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        let files: Vec<ChangedFile> = (0..45)
            .map(|i| ChangedFile {
                path: format!("src/mod_{i}.rs"),
                status: FileDeltaStatus::Modified,
                additions: 15,
                deletions: 3,
                diff_preview: (0..10)
                    .map(|l| format!("+let v_{i}_{l} = \"{}\";", "B".repeat(60)))
                    .collect::<Vec<_>>()
                    .join("\n"),
            })
            .collect();

        let all_paths: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
        let split_resp = serde_json::json!({
            "content": serde_json::json!({
                "summary": "All modules",
                "commits": [{
                    "commit_type": "feat",
                    "scope": "core",
                    "message": "feat(core): update modules",
                    "explanation": "Group module changes",
                    "files": all_paths
                }]
            }).to_string()
        })
        .to_string();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let resp_clone = split_resp.clone();
        let handle = std::thread::spawn(move || {
            let mut captured = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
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
                captured.push((
                    val["prompt"].as_str().unwrap_or("").to_string(),
                    val["n_predict"].as_u64().unwrap_or(0),
                ));
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_clone.len(),
                    resp_clone
                );
                stream.write_all(http_resp.as_bytes()).unwrap();
                stream.flush().unwrap();
            }
            captured
        });

        // 1. Default 1.5B (2048 ctx): 30 files max, 3600 prompt limit, 768 n_predict
        let cfg_default = TsugiConfig {
            llama_server_url: Some(format!("http://{addr}")),
            ..Default::default()
        };
        split_with_local_1_5b(&files, &cfg_default).expect("default local split should succeed");

        // 2. Stronger local (16384 ctx, 1536 gen): 60 files max, expanded prompt & n_predict=1536
        let cfg_strong = TsugiConfig {
            llama_server_url: Some(format!("http://{addr}")),
            max_context_tokens: 16384,
            max_generation_tokens: 1536,
            ..Default::default()
        };
        split_with_local_1_5b(&files, &cfg_strong).expect("stronger local split should succeed");

        let captured = handle.join().unwrap();
        assert_eq!(captured.len(), 2);
        assert_eq!(captured[0].1, 768);
        assert!(!captured[0].0.contains("src/mod_40.rs"));
        assert_eq!(captured[1].1, 1536);
        assert!(captured[1].0.contains("src/mod_40.rs"));
        assert!(captured[1].0.len() > captured[0].0.len() + 2000);
    }
}
