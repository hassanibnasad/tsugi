//! # Git Command Explainer
//!
//! Provides plain-English explanations of Git commands and strategies.
//! Uses a fast Tier-0 static catalog for common commands (<0.1ms, zero RAM)
//! and falls back to the local SLM for complex contextual commands.

use crate::types::{
    EscalationTaskKind, InferenceRoute, RepoState, TsugiConfig, TsugiError,
    resolve_inference_budgets,
};

/// Query a static explanation for a known Git command.
pub fn explain_command_static(cmd: &str) -> Option<&'static str> {
    let trimmed = cmd.trim();

    // Match exact or prefix
    if trimmed.contains("rebase -i") || trimmed.contains("rebase --interactive") {
        return Some(
            "Interactive rebase: Allows you to rewrite, reorder, squash (combine), or edit commits \
             in your local history before sharing them with others."
        );
    }
    if trimmed.contains("rebase --onto") {
        return Some(
            "Rebase --onto: Slices a series of commits off an old branch base and replants them onto \
             a completely new base branch (syntax: git rebase --onto <new-base> <old-base> <branch>)."
        );
    }
    if trimmed.contains("merge --ff-only") {
        return Some(
            "Fast-forward only merge: Advances the branch pointer directly to the target commit \
             without creating a merge commit. Fails safely if the branch has diverged."
        );
    }
    if trimmed.contains("merge --squash") {
        return Some(
            "Squash merge: Takes all changes from the target branch and stages them as a single commit \
             in your current working tree without preserving the individual commit history."
        );
    }
    if trimmed.contains("push --force-with-lease") {
        return Some(
            "Force push with lease: A safe alternative to --force. Overwrites the remote branch only \
             if no one else has pushed new commits since your last fetch, preventing accidental data loss."
        );
    }
    if trimmed.contains("reset --soft") {
        return Some(
            "Soft reset: Moves HEAD back to a previous commit while leaving all file changes intact \
             and staged in your index, making it easy to recombine or edit commits."
        );
    }
    if trimmed.contains("reset --hard") {
        return Some(
            "Hard reset: Resets HEAD, the staging area (index), and your working tree to match the target commit. \
             WARNING: Any uncommitted modifications or untracked changes will be permanently discarded."
        );
    }
    if trimmed.contains("restore --staged") {
        return Some(
            "Restore staged: Unstages files from your index while keeping all your edits in the working tree."
        );
    }
    if trimmed.contains("stash push -u") || trimmed.contains("stash -u") {
        return Some(
            "Stash with untracked: Saves both tracked modifications and untracked files into the stash stack \
             and reverts the working tree to HEAD."
        );
    }
    if trimmed.contains("stash pop") {
        return Some(
            "Stash pop: Reapplies the most recently stashed changes onto your working tree and removes \
             that entry from your stash stack."
        );
    }
    if trimmed.contains("reflog") {
        return Some(
            "Reflog (Reference Log): Records every time HEAD was updated in your local repository. \
             Essential for recovering commits that were accidentally reset or deleted."
        );
    }
    if trimmed.contains("cherry-pick") {
        return Some(
            "Cherry-pick: Applies the exact patch introduced by a specific commit from another branch \
             onto your currently active branch."
        );
    }
    if trimmed.contains("worktree add") {
        return Some(
            "Worktree add: Checks out a different branch into a separate filesystem directory, \
             enabling simultaneous work on multiple branches without switching or stashing."
        );
    }
    if trimmed.contains("worktree prune") {
        return Some(
            "Worktree prune: Cleans up internal administrative metadata for linked worktrees \
             that have been manually deleted from disk."
        );
    }
    if trimmed.contains("submodule update --init --recursive") {
        return Some(
            "Submodule update with recursive init: Clones and checks out all registered submodules and any \
             nested submodules at the commit SHAs recorded by the parent repository."
        );
    }
    if trimmed.contains("fetch --prune") {
        return Some(
            "Fetch prune: Downloads new commits from remote and deletes local tracking branches \
             whose counterparts have been deleted on the remote server."
        );
    }
    if trimmed.contains("add --renormalize") {
        return Some(
            "Renormalize: Forces Git to re-evaluate line endings (CRLF/LF) for all tracked files \
             against current .gitattributes rules."
        );
    }
    if trimmed.contains("commit --amend") {
        return Some(
            "Commit amend: Combines staged changes with the previous commit and allows editing the commit message, \
             replacing the previous commit SHA."
        );
    }
    if trimmed.contains("switch -c") {
        return Some(
            "Switch create: Creates and switches to a new local branch pointing to current HEAD."
        );
    }
    if trimmed.contains("clean -fd") {
        return Some(
            "Clean force directory: Permanently deletes all untracked files and directories from the working tree."
        );
    }
    if trimmed.contains("fsck") {
        return Some(
            "File System Consistency Check: Scans the Git object database for corrupt, unreferenced, or dangling objects."
        );
    }
    if trimmed.contains("bisect") {
        return Some(
            "Git Bisect: Uses binary search through commit history to identify the exact commit that introduced a regression."
        );
    }

    None
}

const EXPLAIN_SYSTEM_PROMPT: &str = "You are tsugi, an expert Git diagnostic and explanation engine. Provide clear, accurate, and contextual explanations of Git commands and strategies.";

fn build_explain_user_prompt(
    cmd: &str,
    state: Option<&RepoState>,
    fact_sheet_limit: usize,
    use_expanded: bool,
) -> String {
    if let Some(s) = state {
        let fact_sheet = if use_expanded {
            s.to_fact_sheet_expanded(fact_sheet_limit)
        } else {
            s.to_fact_sheet_bounded(fact_sheet_limit)
        };
        format!(
            "{fact_sheet}\n\nExplain what this command does and its risk in this repository: `{cmd}`"
        )
    } else {
        format!("Explain what this command does and what is the risk: `{cmd}`")
    }
}

/// Explain a Git command, with contextual repository awareness and LLM fallback.
pub fn explain_command(
    cmd: &str,
    state: Option<&RepoState>,
    config: &TsugiConfig,
) -> Result<String, TsugiError> {
    if let Some(explanation) = explain_command_static(cmd) {
        return Ok(explanation.to_string());
    }

    let backend = crate::engine::LlamaCliBackend;
    if crate::engine::InferenceBackend::is_ready_for_task(
        &backend,
        EscalationTaskKind::SplitOrExplain,
        config,
    ) {
        let probe_state = state
            .cloned()
            .unwrap_or_else(crate::engine::empty_probe_state);
        match crate::backend_client::select_inference_route(
            EscalationTaskKind::SplitOrExplain,
            &probe_state,
            config,
        ) {
            InferenceRoute::Escalated(endpoint) => {
                let route = InferenceRoute::Escalated(endpoint.clone());
                let budgets = resolve_inference_budgets(&route, config);
                let user_prompt = build_explain_user_prompt(
                    cmd,
                    state,
                    budgets.explain_fact_sheet_char_limit,
                    budgets.use_expanded_fact_sheet,
                );
                match crate::backend_client::query_plain_completion(
                    &endpoint,
                    EXPLAIN_SYSTEM_PROMPT,
                    &user_prompt,
                    budgets.explain_generation_tokens,
                    config,
                ) {
                    Ok(answer) if !answer.trim().is_empty() => {
                        return Ok(answer.trim().to_string());
                    }
                    Ok(_) | Err(_) => {
                        if config.escalation_fallback_to_local
                            && crate::engine::is_local_1_5b_ready(config)
                        {
                            let local_budgets =
                                resolve_inference_budgets(&InferenceRoute::Local1_5B, config);
                            let compact_prompt = build_explain_user_prompt(
                                cmd,
                                state,
                                local_budgets.explain_fact_sheet_char_limit,
                                local_budgets.use_expanded_fact_sheet,
                            );
                            let chatml = crate::engine::format_chatml_prompt(
                                EXPLAIN_SYSTEM_PROMPT,
                                &compact_prompt,
                            );
                            if let Ok((answer, _)) = crate::engine::query_local_1_5b_with_messages(
                                &chatml,
                                None,
                                local_budgets.explain_generation_tokens,
                                config,
                            ) && !answer.trim().is_empty()
                            {
                                return Ok(answer.trim().to_string());
                            }
                        }
                    }
                }
            }
            InferenceRoute::Local1_5B => {
                let budgets = resolve_inference_budgets(&InferenceRoute::Local1_5B, config);
                let user_prompt = build_explain_user_prompt(
                    cmd,
                    state,
                    budgets.explain_fact_sheet_char_limit,
                    budgets.use_expanded_fact_sheet,
                );
                let chatml =
                    crate::engine::format_chatml_prompt(EXPLAIN_SYSTEM_PROMPT, &user_prompt);
                if let Ok((answer, _)) = crate::engine::query_local_1_5b_with_messages(
                    &chatml,
                    None,
                    budgets.explain_generation_tokens,
                    config,
                ) && !answer.trim().is_empty()
                {
                    return Ok(answer.trim().to_string());
                }
            }
        }
    }

    // Deterministic offline fallback if no LLM is configured or inference failed
    let parts: Vec<&str> = cmd.split_whitespace().collect();
    if parts.first().copied() == Some("git") && parts.len() > 1 {
        let subcmd = parts[1];
        Ok(format!(
            "Command: '{}'\nSubcommand '{}': Invokes Git's {} subsystem with flags [{}].",
            cmd,
            subcmd,
            subcmd,
            parts[2..].join(" ")
        ))
    } else {
        Ok(format!(
            "Command '{}': Standard Git invocation. Consult `git help {}` for manual page documentation.",
            cmd,
            parts.get(1).copied().unwrap_or("")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_explain_static_known_commands() {
        assert!(explain_command_static("git rebase -i HEAD~3").is_some());
        assert!(explain_command_static("git push --force-with-lease origin main").is_some());
        assert!(explain_command_static("git reset --hard").is_some());
        assert!(explain_command_static("git submodule update --init --recursive").is_some());
    }

    #[test]
    fn test_explain_fallback() {
        let config = TsugiConfig::default();
        let res = explain_command("git custom-tool --flag", None, &config).unwrap();
        assert!(res.contains("custom-tool"));
    }

    #[test]
    fn test_explain_command_dynamic_budgets_local_vs_stronger_local_vs_escalated() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let handle = std::thread::spawn(move || {
            let mut captured = Vec::new();
            while captured.len() < 3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                if request_line.trim().is_empty() {
                    // Ignore bare TCP readiness probes from `is_llama_server_running`.
                    continue;
                }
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
                let idx = captured.len();
                let resp_body = if idx < 2 {
                    captured.push((
                        val["prompt"].as_str().unwrap_or("").to_string(),
                        val["n_predict"].as_u64().unwrap_or(0),
                    ));
                    serde_json::json!({ "content": "Local explanation" }).to_string()
                } else {
                    captured.push((
                        val["messages"][1]["content"]
                            .as_str()
                            .unwrap_or("")
                            .to_string(),
                        val["max_tokens"].as_u64().unwrap_or(0),
                    ));
                    serde_json::json!({
                        "choices": [{
                            "message": { "content": "Escalated explanation" }
                        }]
                    })
                    .to_string()
                };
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

        let mut state = crate::engine::empty_probe_state();
        for i in 0..6 {
            let raw_lines: Vec<String> = (0..30)
                .map(|l| format!("conflict_{i}_line_{l}_{}", "E".repeat(80)))
                .collect();
            state.conflicts.push(crate::types::ConflictEntry {
                path: format!("src/mod_{i}.rs"),
                conflict_type: crate::types::ConflictType::BothModified,
                primary_hunk: Some(crate::types::ConflictHunk {
                    file_path: format!("src/mod_{i}.rs"),
                    ours_branch: "HEAD".to_string(),
                    theirs_branch: "feat".to_string(),
                    ours_content: vec![],
                    theirs_content: vec![],
                    raw_lines,
                    total_lines: 30,
                }),
                hunks: vec![],
            });
        }

        // 1. Default 1.5B (2048 ctx): 2000 char fact sheet + 256 tokens
        let cfg_default = TsugiConfig {
            llama_server_url: Some(format!("http://{addr}")),
            ..Default::default()
        };
        let out1 = explain_command("git custom-cmd --check", Some(&state), &cfg_default).unwrap();
        assert_eq!(out1, "Local explanation");

        // 2. Stronger local (16384 ctx, 768 gen): expanded 16000 char fact sheet + 768 tokens
        let cfg_strong = TsugiConfig {
            llama_server_url: Some(format!("http://{addr}")),
            max_context_tokens: 16384,
            max_generation_tokens: 768,
            ..Default::default()
        };
        let out2 = explain_command("git custom-cmd --check", Some(&state), &cfg_strong).unwrap();
        assert_eq!(out2, "Local explanation");

        // 3. Escalated endpoint: expanded fact sheet + escalated generation tokens
        let cfg_esc = TsugiConfig {
            openai_api_base: Some(format!("http://{addr}/v1")),
            escalated_context_tokens: 32768,
            escalated_generation_tokens: 2048,
            ..Default::default()
        };
        let out3 = explain_command("git custom-cmd --check", Some(&state), &cfg_esc).unwrap();
        assert_eq!(out3, "Escalated explanation");

        let captured = handle.join().unwrap();
        assert_eq!(captured.len(), 3);
        assert_eq!(captured[0].1, 256);
        assert!(captured[0].0.chars().count() < 2600);
        assert_eq!(captured[1].1, 768);
        assert!(captured[1].0.chars().count() > 8000);
        assert_eq!(captured[2].1, 2048);
        assert!(captured[2].0.chars().count() > 12_000);
    }
}
