//! # SLM-Powered Semantic Commit Splitter
//!
//! Uses local GGUF model inference constrained by GBNF grammar (`tsugi_split.gbnf`)
//! to cluster complex, intermingled working tree changes into logical Conventional Commits.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use tracing::{debug, info};

use crate::config;
use crate::engine::{ensure_grammar_content, format_chatml_prompt, query_llm_with_messages};
use crate::types::{ChangedFile, SplitCommitPlan, TsugiConfig, TsugiError};

const TSUGI_SPLIT_GBNF: &str = include_str!("../../../grammars/tsugi_split.gbnf");
const SPLIT_SYSTEM_PROMPT: &str = "You are tsugi (次), an expert Git assistant. Your task is to inspect uncommitted changes and cluster them into atomic, cohesive Conventional Commits (feat, fix, docs, test, refactor, chore, style, perf, ci).\nOutput strictly conforms to the JSON schema with summary and commits array.";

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
        config.max_generation_tokens.max(512),
        config,
    )?;

    debug!("Raw split output: {}", raw_output);

    let mut plan = parse_split_json(&raw_output)?;

    // Validate that all original files are accounted for
    let all_original_paths: HashSet<String> = files.iter().map(|f| f.path.clone()).collect();
    let mut assigned_paths: HashSet<String> = HashSet::new();

    for commit in &mut plan.commits {
        commit.files.retain(|f| all_original_paths.contains(f));
        for f in &commit.files {
            assigned_paths.insert(f.clone());
        }
    }

    // Remove any empty commits
    plan.commits.retain(|c| !c.files.is_empty());

    // Record any unassigned files
    plan.unassigned_files = all_original_paths
        .difference(&assigned_paths)
        .cloned()
        .collect();

    info!(
        "Split inference complete: {} commits produced, {} unassigned files",
        plan.commits.len(),
        plan.unassigned_files.len()
    );

    Ok(plan)
}

fn build_split_user_prompt(files: &[ChangedFile]) -> String {
    const MAX_FILES: usize = 30;
    const MAX_PROMPT_CHARS: usize = 3500;
    let mut prompt = String::from("Cluster these changed files into logical, atomic commits:\n\n");

    let mut included = 0usize;
    for f in files.iter().take(MAX_FILES) {
        let mut entry = format!(
            "- file: \"{}\" ({}, +{}, -{})\n",
            f.path, f.status, f.additions, f.deletions
        );
        if !f.diff_preview.is_empty() && files.len() <= 15 {
            entry.push_str("  diff preview:\n");
            for line in f.diff_preview.lines().take(3) {
                let clipped: String = line.chars().take(120).collect();
                entry.push_str(&format!("    {clipped}\n"));
            }
        }
        if prompt.len() + entry.len() > MAX_PROMPT_CHARS && included > 0 {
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

    prompt
}

/// Construct prompt for the LLM to cluster changed files.
pub fn build_split_prompt(files: &[ChangedFile]) -> String {
    format_chatml_prompt(SPLIT_SYSTEM_PROMPT, &build_split_user_prompt(files))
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
    }
}
