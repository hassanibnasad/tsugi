#[allow(unused_imports)]
use super::*;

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
pub(super) fn build_hunk_prompt(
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

pub(super) fn parse_merge_llm_output(raw: &str) -> Result<MergeLlmJson, TsugiError> {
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
        && let Ok(segments) = split_verify_command_chain(cmd_str)
    {
        for parts in segments {
            let spec = ProcessSpec {
                program: &parts[0],
                args: &parts[1..],
                cwd: repo_path,
                timeout: Duration::from_secs(VERIFY_TIMEOUT_SECS),
                env: &[("CI", "true")],
                non_interactive_git: false,
                max_stdout_bytes: None,
                max_stderr_bytes: None,
                windows_cmd_fallback: true,
                stdin_bytes: None,
            };
            let verify_res = executor::run_process(&spec, CaptureMode::RawBytes);
            let (passed, reason) = match verify_res {
                Ok(out) if out.timed_out => (
                    false,
                    format!("Timed out after {VERIFY_TIMEOUT_SECS}s"),
                ),
                Ok(out) if out.status.is_some_and(|s| s.success()) => (true, String::new()),
                Ok(out) => (
                    false,
                    String::from_utf8_lossy(&out.stderr).trim().to_string(),
                ),
                Err(e) => (false, e.to_string()),
            };
            if !passed {
                if let Some(orig) = backup {
                    let _ = std::fs::write(&full_path, orig);
                }
                return Err(TsugiError::ExecutionFailed {
                    cmd: cmd_str.to_string(),
                    reason: format!("Post-merge verification failed (reverted file): {reason}"),
                });
            }
        }
    }

    let add_out = executor::run_git_args(repo_path, &["add", "--", rel_path], 60).map_err(|e| {
        TsugiError::ExecutionFailed {
            cmd: format!("git add -- {rel_path}"),
            reason: e.to_string(),
        }
    })?;

    if !add_out.success {
        if let Some(orig) = backup {
            let _ = std::fs::write(&full_path, orig);
        }
        return Err(TsugiError::ExecutionFailed {
            cmd: format!("git add -- {rel_path}"),
            reason: add_out.stderr.trim().to_string(),
        });
    }

    info!("Applied and staged 3-way AI conflict resolution for {}", rel_path);
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────────

pub(super) fn has_local_1_5b_available(config: &TsugiConfig) -> bool {
    crate::inference_router::is_local_1_5b_ready(config)
}

pub(super) fn format_sibling_conflict_summaries(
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

pub(super) fn format_incoming_commits_for_merge(state: &RepoState, limit: usize) -> String {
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

pub(super) fn synthesize_escalated_conflict(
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
    let rules_section = read_tools::format_repo_rules_section(repo_path, 4_000);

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
            "{}FILE: {}\nCONFLICT_TYPE: {}\nONGOING_OP: {}\nHUNK_COUNT: {}\n\n\
INCOMING_COMMITS:\n{}\n\n\
SIBLING_CONFLICTED_FILES:\n{}\n\n\
HUNKS_OVERVIEW:\n{}\n\n\
STAGE_1_BASE (:1:):\n```\n{}\n```\n\n\
STAGE_2_OURS (:2:):\n```\n{}\n```\n\n\
STAGE_3_THEIRS (:3:):\n```\n{}\n```\n\n\
CURRENT_WORKING_FILE:\n```\n{}\n```\n\n\
Call `submit_merge_resolution` with the complete conflict-free file content in `resolved_code`.",
            rules_section,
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
            "{}FILE: {}\nCONFLICT_TYPE: {}\nHUNK: {}/{}\nONGOING_OP: {}\n\n\
INCOMING_COMMITS:\n{}\n\n\
SIBLING_CONFLICTED_FILES:\n{}\n\n\
CONTEXT_BEFORE:\n```\n{}\n```\n\n\
BASE_ANCESTOR:\n```\n{}\n```\n\n\
OURS ({}):\n```\n{}\n```\n\n\
THEIRS ({}):\n```\n{}\n```\n\n\
CONTEXT_AFTER:\n```\n{}\n```\n\n\
Call `submit_merge_resolution` with the merged replacement lines for this hunk only.",
            rules_section,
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

