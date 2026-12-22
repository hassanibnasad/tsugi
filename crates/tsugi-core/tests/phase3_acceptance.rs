//! Black-box acceptance tests for Tsugi Phase 3 (`R1.3 + R2`).
//!
//! Uses only `tsugi_core`'s public API, real Git repositories, `SafetyVault`
//! isolated in temporary directories, and hermetic `TcpListener` HTTP mocks.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{json, Value};
use tempfile::TempDir;

use tsugi_core::explain::explain_command;
use tsugi_core::guardrail;
use tsugi_core::merge_resolver::{contains_conflict_markers, resolve_and_verify_batch};
use tsugi_core::probe::probe_repo_state;
use tsugi_core::read_tools::execute_read_only_tool;
use tsugi_core::split_inference::split_with_llm;
use tsugi_core::types::{
    is_stronger_local_model, resolve_inference_budgets, AgentDecision, AgentObservation,
    BackendProtocol, ChangedFile, EscalatedEndpoint, ExecutionStep, FileDeltaStatus,
    InferenceRoute, PlanSource, ReadOnlyToolCall, RepoState, ResolutionPlan, RiskTier,
    SessionTurn, TsugiConfig, TsugiError,
};
use tsugi_core::{
    AgentPlanOutcome, InferenceBackend, LlamaCliBackend, SafetyVault, TsugiEngine,
};

// ─────────────────────────────────────────────────────────────────────────────
// Shared Black-Box Test Helpers
// ─────────────────────────────────────────────────────────────────────────────

struct CapturedHttpRequest {
    path: String,
    body: Value,
}

fn spawn_mock_http_server(
    responses: Vec<Value>,
) -> (String, Arc<AtomicUsize>, JoinHandle<Vec<CapturedHttpRequest>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock TcpListener");
    let addr = listener.local_addr().expect("local_addr");
    let base_url = format!("http://{addr}");
    let request_count = Arc::new(AtomicUsize::new(0));
    let count_clone = Arc::clone(&request_count);

    let handle = std::thread::spawn(move || {
        let mut captured = Vec::with_capacity(responses.len());
        for resp_json in responses {
            let (mut stream, _) = listener.accept().expect("accept HTTP connection");
            count_clone.fetch_add(1, Ordering::SeqCst);

            let mut reader = BufReader::new(stream.try_clone().expect("clone TcpStream"));
            let mut request_line = String::new();
            reader
                .read_line(&mut request_line)
                .expect("read request line");
            let path = request_line
                .split_whitespace()
                .nth(1)
                .unwrap_or("/")
                .to_string();

            let mut content_length: usize = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).expect("read header line");
                if line == "\r\n" || line == "\n" || line.is_empty() {
                    break;
                }
                let lower = line.to_ascii_lowercase();
                if let Some(len_str) = lower.strip_prefix("content-length:") {
                    content_length = len_str.trim().parse::<usize>().unwrap_or(0);
                }
            }

            let mut body_bytes = vec![0u8; content_length];
            if content_length > 0 {
                reader.read_exact(&mut body_bytes).expect("read HTTP body");
            }
            let body: Value = serde_json::from_slice(&body_bytes).unwrap_or(Value::Null);
            captured.push(CapturedHttpRequest { path, body });

            let resp_body = resp_json.to_string();
            let http_resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            );
            stream
                .write_all(http_resp.as_bytes())
                .expect("write HTTP response");
            stream.flush().ok();
        }
        captured
    });

    (base_url, request_count, handle)
}

fn spawn_unused_http_server() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind unused TcpListener");
    let addr = listener.local_addr().expect("local_addr");
    let url = format!("http://{addr}");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    listener
        .set_nonblocking(true)
        .expect("set_nonblocking on listener");

    std::thread::spawn(move || {
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_secs(3) {
            if let Ok((mut stream, _)) = listener.accept() {
                hits_clone.fetch_add(1, Ordering::SeqCst);
                let _ = stream
                    .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    });

    (url, hits)
}

fn run_git(repo_dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo_dir)
        .output()
        .unwrap_or_else(|e| panic!("failed running git {args:?}: {e}"));
    if !out.status.success() {
        panic!(
            "git {:?} failed (status {:?}):\nstdout: {}\nstderr: {}",
            args,
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn run_git_expect_conflict(repo_dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo_dir)
        .output()
        .unwrap_or_else(|e| panic!("failed running git {args:?}: {e}"));
    assert!(
        !out.status.success(),
        "expected git {args:?} to stop with merge conflict"
    );
}

fn init_git_repo(dir: &Path) {
    run_git(dir, &["init", "-b", "main"]);
    run_git(dir, &["config", "user.name", "Tsugi Test"]);
    run_git(dir, &["config", "user.email", "tsugi@example.com"]);
}

fn open_isolated_vault(tmp: &TempDir) -> SafetyVault {
    SafetyVault::open(&tmp.path().join("tsugi_test_ledger.sqlite")).expect("open isolated vault")
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent dirs");
    }
    std::fs::write(path, content).expect("write file");
}

fn openai_tool_call_response(id: &str, name: &str, arguments: Value) -> Value {
    json!({
        "id": "chatcmpl_mock",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": Value::Null,
                "tool_calls": [{
                    "id": id,
                    "type": "function",
                    "function": {
                        "name": name,
                        "arguments": arguments.to_string()
                    }
                }]
            }
        }]
    })
}

fn openai_text_response(content: &str) -> Value {
    json!({
        "id": "chatcmpl_text_mock",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": content
            }
        }]
    })
}

fn build_large_padded_file_parts(top_marker: &str) -> (String, String, String) {
    let mut top = format!("// {top_marker}\n");
    for i in 0..220 {
        top.push_str(&format!(
            "pub fn pad_top_{i:03}() -> usize {{ {i} + 1000 }}\n"
        ));
    }

    let mut mid = String::new();
    for i in 0..220 {
        mid.push_str(&format!(
            "pub fn pad_mid_{i:03}() -> usize {{ {i} + 2000 }}\n"
        ));
    }

    let mut bot = String::new();
    for i in 0..180 {
        bot.push_str(&format!(
            "pub fn pad_bot_{i:03}() -> usize {{ {i} + 3000 }}\n"
        ));
    }

    (top, mid, bot)
}

fn extract_prompt_text_from_openai_body(body: &Value) -> String {
    body["messages"]
        .as_array()
        .map(|msgs| {
            msgs.iter()
                .filter_map(|m| m.get("content").and_then(|c| c.as_str()))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn extract_base_ancestor_block(prompt_text: &str) -> &str {
    let start_marker = "BASE_ANCESTOR:\n```\n";
    let start = prompt_text
        .find(start_marker)
        .expect("prompt must contain BASE_ANCESTOR block")
        + start_marker.len();
    let rest = &prompt_text[start..];
    let end = rest
        .find("\n```")
        .expect("BASE_ANCESTOR block must terminate with ```");
    &rest[..end]
}

// ─────────────────────────────────────────────────────────────────────────────
// 1. Bounded Read-Only Codebase Tools
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn phase3_read_only_tools_direct_safety_and_bounds() {
    let tmp = TempDir::new().expect("tempdir");
    let repo_dir = tmp.path().join("tools_repo");
    std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
    init_git_repo(&repo_dir);

    let mut alpha_lines = String::from("// alpha header\n");
    for i in 2..=450 {
        if i == 250 {
            alpha_lines.push_str("pub const NEEDLE: &str = \"needle_regex_special_(a+)+$\";\n");
        } else {
            alpha_lines.push_str(&format!("pub fn f_{i:03}() -> usize {{ {i} }}\n"));
        }
    }

    write_file(
        &repo_dir.join("Cargo.toml"),
        "[package]\nname = \"tools_demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &repo_dir.join("Cargo.lock"),
        "# lock v3\n[[package]]\nname = \"tools_demo\"\nversion = \"0.1.0\"\n",
    );
    write_file(&repo_dir.join("src/alpha.rs"), &alpha_lines);
    write_file(&repo_dir.join("src/beta.rs"), "pub fn beta() -> i32 { 1 }\n");
    // target/ should be ignored by search_code
    write_file(
        &repo_dir.join("target/generated.rs"),
        "needle_regex_special_(a+)+$\n",
    );
    run_git(&repo_dir, &["add", "."]);
    run_git(&repo_dir, &["commit", "-m", "chore: initial repo"]);

    // Second commit + conflict on src/beta.rs and Cargo.lock
    run_git(&repo_dir, &["checkout", "-b", "feat/beta"]);
    write_file(&repo_dir.join("src/beta.rs"), "pub fn beta() -> i32 { 2 }\n");
    write_file(
        &repo_dir.join("Cargo.lock"),
        "# lock v3\n[[package]]\nname = \"tools_demo\"\nversion = \"0.2.0\"\n",
    );
    run_git(&repo_dir, &["add", "src/beta.rs", "Cargo.lock"]);
    run_git(&repo_dir, &["commit", "-m", "feat: update beta and lock"]);

    run_git(&repo_dir, &["checkout", "main"]);
    write_file(&repo_dir.join("src/beta.rs"), "pub fn beta() -> i32 { 3 }\n");
    write_file(
        &repo_dir.join("Cargo.lock"),
        "# lock v3\n[[package]]\nname = \"tools_demo\"\nversion = \"0.1.1\"\n",
    );
    run_git(&repo_dir, &["add", "src/beta.rs", "Cargo.lock"]);
    run_git(&repo_dir, &["commit", "-m", "main: update beta and lock"]);

    run_git_expect_conflict(&repo_dir, &["merge", "feat/beta"]);

    // 1a. read_file allows lockfiles while write guardrail blocks them
    assert!(guardrail::validate_repo_relative_path(&repo_dir, "Cargo.lock").is_err());
    let (lock_out, lock_err) = execute_read_only_tool(
        &repo_dir,
        &ReadOnlyToolCall::ReadFile {
            path: "Cargo.lock".to_string(),
            start: Some(1),
            end: Some(20),
        },
        32_768,
    );
    assert!(!lock_err, "read_file must allow lockfiles: {lock_out}");
    assert!(lock_out.contains("tools_demo"));

    // 1b. read_file blocks .git/ (case-insensitive) and path traversal
    for blocked in [".git/HEAD", ".GIT/config", "../escape.txt", "src/../../etc/passwd"] {
        let (out, is_err) = execute_read_only_tool(
            &repo_dir,
            &ReadOnlyToolCall::ReadFile {
                path: blocked.to_string(),
                start: None,
                end: None,
            },
            4096,
        );
        assert!(is_err, "read_file must block `{blocked}`, got: {out}");
    }

    // 1c. read_file clamps >400 lines cleanly
    let (alpha_out, alpha_err) = execute_read_only_tool(
        &repo_dir,
        &ReadOnlyToolCall::ReadFile {
            path: "src/alpha.rs".to_string(),
            start: Some(1),
            end: Some(500),
        },
        32_768,
    );
    assert!(!alpha_err, "alpha read_file failed: {alpha_out}");
    assert!(alpha_out.contains("400: pub fn f_400()"));
    assert!(!alpha_out.contains("401: "));
    assert!(alpha_out.contains("capped at 400 lines"));

    // 1d. search_code literal search on subdirectory prefix (no ReDoS, skips target/)
    let (search_out, search_err) = execute_read_only_tool(
        &repo_dir,
        &ReadOnlyToolCall::SearchCode {
            query: "needle_regex_special_(a+)+$".to_string(),
            path: Some("src/".to_string()),
        },
        16_384,
    );
    assert!(!search_err, "search_code failed: {search_out}");
    assert!(search_out.contains("src/alpha.rs:250:"));
    assert!(!search_out.contains("target/generated.rs"));

    let (empty_q_out, empty_q_err) = execute_read_only_tool(
        &repo_dir,
        &ReadOnlyToolCall::SearchCode {
            query: "   ".to_string(),
            path: None,
        },
        4096,
    );
    assert!(empty_q_err, "empty query must error: {empty_q_out}");

    // 1e. git_show_commit rejects flag injection & resolves valid commit OID
    for bad_ref in ["--output=/tmp/pwned", "HEAD..HEAD~1", "-p"] {
        let (out, is_err) = execute_read_only_tool(
            &repo_dir,
            &ReadOnlyToolCall::GitShowCommit {
                sha: bad_ref.to_string(),
                path: None,
            },
            4096,
        );
        assert!(is_err, "git_show_commit must reject `{bad_ref}`: {out}");
    }

    let (show_out, show_err) = execute_read_only_tool(
        &repo_dir,
        &ReadOnlyToolCall::GitShowCommit {
            sha: "HEAD~1".to_string(),
            path: Some("src/alpha.rs".to_string()),
        },
        16_384,
    );
    assert!(!show_err, "git_show_commit HEAD~1 failed: {show_out}");
    assert!(show_out.contains("chore: initial repo"));
    assert!(show_out.contains("src/alpha.rs"));

    // 1f. list_all_conflicts lists multi-file conflicts with lockfile flags
    let (conflicts_out, conflicts_err) = execute_read_only_tool(
        &repo_dir,
        &ReadOnlyToolCall::ListAllConflicts,
        16_384,
    );
    assert!(!conflicts_err, "list_all_conflicts failed: {conflicts_out}");
    assert!(conflicts_out.contains("ONGOING_OP: MERGE"));
    assert!(conflicts_out.contains("TOTAL_CONFLICTS: 2"));
    assert!(conflicts_out.contains("src/beta.rs") && conflicts_out.contains("lockfile=false"));
    assert!(conflicts_out.contains("Cargo.lock") && conflicts_out.contains("lockfile=true"));
}

#[test]
fn phase3_read_only_tools_end_to_end_plan_agentic() {
    let tmp = TempDir::new().expect("tempdir");
    let repo_dir = tmp.path().join("agent_tools_repo");
    std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
    init_git_repo(&repo_dir);

    write_file(
        &repo_dir.join("Cargo.toml"),
        "[package]\nname = \"agent_tools\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &repo_dir.join("Cargo.lock"),
        "# base lock\n[[package]]\nname = \"agent_tools\"\nversion = \"0.1.0\"\n",
    );
    write_file(
        &repo_dir.join("src/helper.rs"),
        "pub const TOKEN: &str = \"UNIQUE_HELPER_TOKEN_P3\";\npub fn val() -> i32 { 42 }\n",
    );
    write_file(&repo_dir.join("src/lib.rs"), "pub mod helper;\npub fn x() -> i32 { 1 }\n");
    run_git(&repo_dir, &["add", "."]);
    run_git(&repo_dir, &["commit", "-m", "chore: initial commit"]);

    run_git(&repo_dir, &["checkout", "-b", "feat/x"]);
    write_file(&repo_dir.join("src/lib.rs"), "pub mod helper;\npub fn x() -> i32 { 2 }\n");
    run_git(&repo_dir, &["add", "src/lib.rs"]);
    run_git(&repo_dir, &["commit", "-m", "feat: x=2"]);

    run_git(&repo_dir, &["checkout", "main"]);
    write_file(&repo_dir.join("src/lib.rs"), "pub mod helper;\npub fn x() -> i32 { 3 }\n");
    run_git(&repo_dir, &["add", "src/lib.rs"]);
    run_git(&repo_dir, &["commit", "-m", "main: x=3"]);
    run_git_expect_conflict(&repo_dir, &["merge", "feat/x"]);

    let responses = vec![
        openai_tool_call_response(
            "tc_1",
            "read_file",
            json!({ "path": "Cargo.lock", "start": 1, "end": 10 }),
        ),
        openai_tool_call_response(
            "tc_2",
            "search_code",
            json!({ "query": "UNIQUE_HELPER_TOKEN_P3", "path": "src/" }),
        ),
        openai_tool_call_response(
            "tc_3",
            "git_show_commit",
            json!({ "sha": "HEAD~1", "path": "src/helper.rs" }),
        ),
        openai_tool_call_response("tc_4", "list_all_conflicts", json!({})),
        openai_tool_call_response(
            "tc_5",
            "propose_plan",
            json!({
                "root_cause": "Inspected codebase and conflict state cleanly",
                "risk_tier": "READ_ONLY",
                "execution_steps": [{
                    "cmd": "git status",
                    "explanation": "Confirm conflicted working tree status",
                    "requires_confirmation": false
                }],
                "rollback_cmd": "git status",
                "confidence": 0.98
            }),
        ),
    ];

    let (base_url, hits, handle) = spawn_mock_http_server(responses);
    let cfg = TsugiConfig {
        merge_api_base: Some(base_url),
        merge_model: Some("gpt-4o".to_string()),
        ..Default::default()
    };

    let vault = open_isolated_vault(&tmp);
    let engine = TsugiEngine::with_components(cfg, vault, Box::new(LlamaCliBackend));

    let outcome = engine
        .plan_agentic(
            &repo_dir,
            "inspect lockfile, helper token, commit history, and conflicts before planning",
            &[],
        )
        .expect("plan_agentic with read-only tools");

    assert_eq!(hits.load(Ordering::SeqCst), 5);
    match outcome {
        AgentPlanOutcome::Ready { plan, observations } => {
            assert_eq!(observations.len(), 4);
            assert!(observations[0].cmd.starts_with("read_file(Cargo.lock"));
            assert!(observations[0].output.contains("agent_tools"));
            assert!(observations[1].cmd.contains("search_code(\"UNIQUE_HELPER_TOKEN_P3\", src/)"));
            assert!(observations[1].output.contains("src/helper.rs"));
            assert!(observations[2].cmd.contains("git_show_commit(HEAD~1, src/helper.rs)"));
            assert!(observations[2].output.contains("chore: initial commit"));
            assert_eq!(observations[3].cmd, "list_all_conflicts()");
            assert!(observations[3].output.contains("src/lib.rs"));
            assert_eq!(plan.execution_steps[0].cmd, "git status");
        }
        other => panic!("expected AgentPlanOutcome::Ready, got {other:?}"),
    }

    let captured = handle.join().expect("join mock server");
    assert_eq!(captured.len(), 5);
    assert_eq!(captured[0].path, "/chat/completions");
    // Verify tools advertised on turn 1 and prior tool outputs fed back into turn 5
    let turn1_str = captured[0].body.to_string();
    for tool_name in [
        "read_file",
        "search_code",
        "git_show_commit",
        "list_all_conflicts",
    ] {
        assert!(
            turn1_str.contains(tool_name),
            "missing `{tool_name}` in escalated agent_planning_tools"
        );
    }
    let turn5_str = captured[4].body.to_string();
    assert!(turn5_str.contains("UNIQUE_HELPER_TOKEN_P3"));
    assert!(turn5_str.contains("chore: initial commit"));
}

#[test]
fn phase3_read_only_tools_end_to_end_escalated_merge_synthesis() {
    let tmp = TempDir::new().expect("tempdir");
    let repo_dir = tmp.path().join("merge_tools_repo");
    std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
    init_git_repo(&repo_dir);

    write_file(
        &repo_dir.join("Cargo.toml"),
        "[package]\nname = \"merge_tools\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &repo_dir.join("src/lib.rs"),
        "pub mod caller;\n\npub fn compute(a: i32) -> i32 {\n    a + 1\n}\n",
    );
    write_file(
        &repo_dir.join("src/caller.rs"),
        "use crate::compute;\n\npub fn run() -> i32 {\n    compute(10)\n}\n",
    );
    run_git(&repo_dir, &["add", "."]);
    run_git(&repo_dir, &["commit", "-m", "chore: base"]);

    run_git(&repo_dir, &["checkout", "-b", "feat/two-arg"]);
    write_file(
        &repo_dir.join("src/lib.rs"),
        "pub mod caller;\n\npub fn compute(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
    );
    write_file(
        &repo_dir.join("src/caller.rs"),
        "use crate::compute;\n\npub fn run() -> i32 {\n    compute(10, 20)\n}\n",
    );
    run_git(&repo_dir, &["add", "src/lib.rs", "src/caller.rs"]);
    run_git(&repo_dir, &["commit", "-m", "feat: two-arg compute + caller"]);

    run_git(&repo_dir, &["checkout", "main"]);
    write_file(
        &repo_dir.join("src/lib.rs"),
        "pub mod caller;\n\npub fn compute(a: i32) -> i32 {\n    a * 2\n}\n",
    );
    run_git(&repo_dir, &["add", "src/lib.rs"]);
    run_git(&repo_dir, &["commit", "-m", "main: double compute"]);

    run_git_expect_conflict(&repo_dir, &["merge", "feat/two-arg"]);
    let state = probe_repo_state(&repo_dir).expect("probe conflict");
    assert_eq!(state.conflicts.len(), 1);

    // Multi-turn query_structured_merge_synthesis_with_tools:
    // list_all_conflicts -> search_code -> read_file(src/caller.rs) -> submit_merge_resolution
    let responses = vec![
        openai_tool_call_response("m_1", "list_all_conflicts", json!({})),
        openai_tool_call_response(
            "m_2",
            "search_code",
            json!({ "query": "compute(", "path": "src/" }),
        ),
        openai_tool_call_response(
            "m_3",
            "read_file",
            json!({ "path": "src/caller.rs", "start": 1, "end": 20 }),
        ),
        openai_tool_call_response(
            "m_4",
            "submit_merge_resolution",
            json!({
                "rationale": "Checked caller.rs and preserved 2-arg signature with main doubling logic",
                "resolved_code": "pub mod caller;\n\npub fn compute(a: i32, b: i32) -> i32 {\n    (a * 2) + b\n}\n",
                "confidence": 0.96
            }),
        ),
    ];

    let (base_url, hits, handle) = spawn_mock_http_server(responses);
    let cfg = TsugiConfig {
        merge_api_base: Some(base_url),
        merge_model: Some("gpt-4o".to_string()),
        auto_detect_verify_cmd: true,
        ..Default::default()
    };

    let vault = open_isolated_vault(&tmp);
    let result = resolve_and_verify_batch(&repo_dir, &state, &state.conflicts, &vault, &cfg)
        .expect("escalated merge with read-only tools should verify on first pass");

    assert_eq!(hits.load(Ordering::SeqCst), 4);
    assert_eq!(result.repair_iterations_used, 0);
    assert_eq!(result.resolved_files, vec!["src/lib.rs".to_string()]);
    assert!(!result.rolled_back);

    let captured = handle.join().expect("join mock server");
    assert_eq!(captured.len(), 4);
    // Turn 4 request must carry tool results from list_all_conflicts, search_code, and read_file
    let turn4_body = captured[3].body.to_string();
    assert!(turn4_body.contains("TOTAL_CONFLICTS: 1"));
    assert!(turn4_body.contains("src/caller.rs"));
    assert!(turn4_body.contains("compute(10, 20)"));
}

// ─────────────────────────────────────────────────────────────────────────────
// 2. `:1:` Hunk-Base Extraction
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn phase3_hunk_base_extraction_large_multi_hunk_merge_style() {
    let tmp = TempDir::new().expect("tempdir");
    let repo_dir = tmp.path().join("hunk_base_repo");
    std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
    init_git_repo(&repo_dir);
    // Explicitly enforce standard `merge` conflictStyle (no `|||||||` markers)
    run_git(&repo_dir, &["config", "merge.conflictStyle", "merge"]);

    let (top, mid, bot) = build_large_padded_file_parts("TOP_OF_BASE_DO_NOT_LEAK_INTO_HUNKS");

    let base_src = format!(
        "{top}\
pub fn hunk_one() -> &'static str {{\n    \"BASE_HUNK_1_ALIGNED\"\n}}\n\
{mid}\
pub fn hunk_two() -> &'static str {{\n    \"BASE_HUNK_2_ALIGNED\"\n}}\n\
{bot}"
    );
    let feat_src = format!(
        "{top}\
pub fn hunk_one() -> &'static str {{\n    \"FEAT_HUNK_1\"\n}}\n\
{mid}\
pub fn hunk_two() -> &'static str {{\n    \"FEAT_HUNK_2\"\n}}\n\
{bot}"
    );
    let main_src = format!(
        "{top}\
pub fn hunk_one() -> &'static str {{\n    \"MAIN_HUNK_1\"\n}}\n\
{mid}\
pub fn hunk_two() -> &'static str {{\n    \"MAIN_HUNK_2\"\n}}\n\
{bot}"
    );
    assert!(
        base_src.chars().count() > 26_000,
        "file must exceed 24,576 chars to trigger large-file hunk splicing"
    );

    write_file(&repo_dir.join("src/big.rs"), &base_src);
    run_git(&repo_dir, &["add", "src/big.rs"]);
    run_git(&repo_dir, &["commit", "-m", "base large file"]);

    run_git(&repo_dir, &["checkout", "-b", "feat/hunks"]);
    write_file(&repo_dir.join("src/big.rs"), &feat_src);
    run_git(&repo_dir, &["add", "src/big.rs"]);
    run_git(&repo_dir, &["commit", "-m", "feat modify both hunks"]);

    run_git(&repo_dir, &["checkout", "main"]);
    write_file(&repo_dir.join("src/big.rs"), &main_src);
    run_git(&repo_dir, &["add", "src/big.rs"]);
    run_git(&repo_dir, &["commit", "-m", "main modify both hunks"]);

    run_git_expect_conflict(&repo_dir, &["merge", "feat/hunks"]);
    let working = std::fs::read_to_string(repo_dir.join("src/big.rs")).unwrap();
    assert!(!working.contains("|||||||"), "must use merge conflictStyle");
    assert!(working.chars().count() > 26_000);

    let state = probe_repo_state(&repo_dir).expect("probe large multi-hunk repo");
    assert_eq!(state.conflicts.len(), 1);
    assert_eq!(state.conflicts[0].hunks.len(), 2);

    let responses = vec![
        openai_tool_call_response(
            "h_1",
            "submit_merge_resolution",
            json!({
                "rationale": "Resolve hunk 1",
                "resolved_code": "    \"MERGED_HUNK_1\"",
                "confidence": 0.9
            }),
        ),
        openai_tool_call_response(
            "h_2",
            "submit_merge_resolution",
            json!({
                "rationale": "Resolve hunk 2",
                "resolved_code": "    \"MERGED_HUNK_2\"",
                "confidence": 0.9
            }),
        ),
    ];

    let (base_url, hits, handle) = spawn_mock_http_server(responses);
    let cfg = TsugiConfig {
        merge_api_base: Some(base_url),
        merge_model: Some("gpt-4o".to_string()),
        auto_detect_verify_cmd: false,
        ..Default::default()
    };

    let vault = open_isolated_vault(&tmp);
    let result = resolve_and_verify_batch(&repo_dir, &state, &state.conflicts, &vault, &cfg)
        .expect("large multi-hunk merge should succeed");
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    assert_eq!(result.resolved_files, vec!["src/big.rs".to_string()]);

    let captured = handle.join().expect("join mock server");
    assert_eq!(captured.len(), 2);

    let prompt1 = extract_prompt_text_from_openai_body(&captured[0].body);
    let base1 = extract_base_ancestor_block(&prompt1);
    assert!(
        base1.contains("BASE_HUNK_1_ALIGNED"),
        "hunk 1 BASE_ANCESTOR must contain aligned base line, got: {base1}"
    );
    assert!(
        !base1.contains("TOP_OF_BASE_DO_NOT_LEAK_INTO_HUNKS"),
        "hunk 1 BASE_ANCESTOR must NOT fall back to top of :1:, got: {base1}"
    );
    assert!(!base1.contains("BASE_HUNK_2_ALIGNED"));

    let prompt2 = extract_prompt_text_from_openai_body(&captured[1].body);
    let base2 = extract_base_ancestor_block(&prompt2);
    assert!(
        base2.contains("BASE_HUNK_2_ALIGNED"),
        "hunk 2 BASE_ANCESTOR must contain aligned base line, got: {base2}"
    );
    assert!(
        !base2.contains("TOP_OF_BASE_DO_NOT_LEAK_INTO_HUNKS"),
        "hunk 2 BASE_ANCESTOR must NOT fall back to top of :1:, got: {base2}"
    );
    assert!(!base2.contains("BASE_HUNK_1_ALIGNED"));
}

#[test]
fn phase3_hunk_base_extraction_diff3_vs_merge_pure_insertion() {
    for conflict_style in ["diff3", "merge"] {
        let tmp = TempDir::new().expect("tempdir");
        let repo_dir = tmp.path().join(format!("pure_ins_{conflict_style}"));
        std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
        init_git_repo(&repo_dir);
        run_git(&repo_dir, &["config", "merge.conflictStyle", conflict_style]);

        let (top, mid, bot) =
            build_large_padded_file_parts("TOP_OF_BASE_PURE_INSERTION_GUARD");
        let base_src = format!("{top}pub fn anchor_before() {{}}\npub fn anchor_after() {{}}\n{mid}{bot}");
        let feat_src = format!(
            "{top}pub fn anchor_before() {{}}\npub fn inserted_feat() {{}}\npub fn anchor_after() {{}}\n{mid}{bot}"
        );
        let main_src = format!(
            "{top}pub fn anchor_before() {{}}\npub fn inserted_main() {{}}\npub fn anchor_after() {{}}\n{mid}{bot}"
        );
        assert!(base_src.chars().count() > 26_000);

        write_file(&repo_dir.join("src/ins.rs"), &base_src);
        run_git(&repo_dir, &["add", "src/ins.rs"]);
        run_git(&repo_dir, &["commit", "-m", "base"]);

        run_git(&repo_dir, &["checkout", "-b", "feat/ins"]);
        write_file(&repo_dir.join("src/ins.rs"), &feat_src);
        run_git(&repo_dir, &["add", "src/ins.rs"]);
        run_git(&repo_dir, &["commit", "-m", "feat insert"]);

        run_git(&repo_dir, &["checkout", "main"]);
        write_file(&repo_dir.join("src/ins.rs"), &main_src);
        run_git(&repo_dir, &["add", "src/ins.rs"]);
        run_git(&repo_dir, &["commit", "-m", "main insert"]);

        run_git_expect_conflict(&repo_dir, &["merge", "feat/ins"]);
        let working = std::fs::read_to_string(repo_dir.join("src/ins.rs")).unwrap();
        if conflict_style == "diff3" {
            assert!(working.contains("|||||||"));
        } else {
            assert!(!working.contains("|||||||"));
        }

        let state = probe_repo_state(&repo_dir).expect("probe pure insertion");
        let responses = vec![openai_tool_call_response(
            "ins_1",
            "submit_merge_resolution",
            json!({
                "rationale": "Keep both inserted functions",
                "resolved_code": "pub fn inserted_main() {}\npub fn inserted_feat() {}",
                "confidence": 0.95
            }),
        )];
        let (base_url, hits, handle) = spawn_mock_http_server(responses);
        let cfg = TsugiConfig {
            merge_api_base: Some(base_url),
            merge_model: Some("gpt-4o".to_string()),
            auto_detect_verify_cmd: false,
            ..Default::default()
        };

        let vault = open_isolated_vault(&tmp);
        let _ = resolve_and_verify_batch(&repo_dir, &state, &state.conflicts, &vault, &cfg)
            .expect("pure insertion resolve should succeed");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        let captured = handle.join().expect("join mock server");
        let prompt = extract_prompt_text_from_openai_body(&captured[0].body);
        let base_block = extract_base_ancestor_block(&prompt);
        assert_eq!(
            base_block.trim(),
            "(empty common ancestor — pure insertion)",
            "style={conflict_style} pure insertion must report empty common ancestor, got: {base_block}"
        );
        assert!(!base_block.contains("TOP_OF_BASE_PURE_INSERTION_GUARD"));
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 3. Deterministic Conflict Handlers Without an LLM
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn phase3_deterministic_whitespace_resolution_and_bailouts() {
    // 3A. Pure horizontal spacing + blank-line conflict in .rs resolves with 0 LLM calls
    {
        let tmp = TempDir::new().expect("tempdir");
        let repo_dir = tmp.path().join("ws_ok");
        std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
        init_git_repo(&repo_dir);

        write_file(
            &repo_dir.join("src/ws.rs"),
            "pub fn calc() -> i32 {\n    let x = 1;\n    x + 1\n}\n",
        );
        run_git(&repo_dir, &["add", "src/ws.rs"]);
        run_git(&repo_dir, &["commit", "-m", "base"]);

        run_git(&repo_dir, &["checkout", "-b", "feat/ws"]);
        write_file(
            &repo_dir.join("src/ws.rs"),
            "pub fn calc() -> i32 {\n    let x = 1;\n\n    x  +  1\n}\n",
        );
        run_git(&repo_dir, &["add", "src/ws.rs"]);
        run_git(&repo_dir, &["commit", "-m", "feat spacing"]);

        run_git(&repo_dir, &["checkout", "main"]);
        write_file(
            &repo_dir.join("src/ws.rs"),
            "pub fn calc() -> i32 {\n    let   x  =  1;\n    x + 1\n}\n",
        );
        run_git(&repo_dir, &["add", "src/ws.rs"]);
        run_git(&repo_dir, &["commit", "-m", "main spacing"]);

        run_git_expect_conflict(&repo_dir, &["merge", "feat/ws"]);
        let state = probe_repo_state(&repo_dir).expect("probe ws conflict");
        assert_eq!(state.conflicts.len(), 1);

        let (trap_url, hits) = spawn_unused_http_server();
        let cfg = TsugiConfig {
            merge_api_base: Some(trap_url),
            merge_model: Some("gpt-4o".to_string()),
            auto_detect_verify_cmd: false,
            ..Default::default()
        };

        let vault = open_isolated_vault(&tmp);
        let result = resolve_and_verify_batch(&repo_dir, &state, &state.conflicts, &vault, &cfg)
            .expect("pure whitespace conflict must resolve deterministically");

        assert_eq!(hits.load(Ordering::SeqCst), 0, "must make 0 LLM HTTP calls");
        assert_eq!(result.deterministic_files, vec!["src/ws.rs".to_string()]);
        assert_eq!(result.resolved_files, vec!["src/ws.rs".to_string()]);
        let disk = std::fs::read_to_string(repo_dir.join("src/ws.rs")).unwrap();
        assert!(!contains_conflict_markers(&disk));
        let repo = git2::Repository::open(&repo_dir).unwrap();
        assert!(!repo.index().unwrap().has_conflicts());
    }

    // 3B. Python indentation conflict (.py) must NOT falsely resolve deterministically
    {
        let tmp = TempDir::new().expect("tempdir");
        let repo_dir = tmp.path().join("py_indent");
        std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
        init_git_repo(&repo_dir);

        write_file(
            &repo_dir.join("app.py"),
            "def f(flag):\n    if flag:\n        return 1\n",
        );
        run_git(&repo_dir, &["add", "app.py"]);
        run_git(&repo_dir, &["commit", "-m", "base"]);

        run_git(&repo_dir, &["checkout", "-b", "feat/indent"]);
        write_file(
            &repo_dir.join("app.py"),
            "def f(flag):\n    if flag:\n        return 2\n    return 2\n",
        );
        // Make conflict strictly on indentation of the same line
        write_file(
            &repo_dir.join("app.py"),
            "def f(flag):\n    if flag:\n            return 1\n",
        );
        run_git(&repo_dir, &["add", "app.py"]);
        run_git(&repo_dir, &["commit", "-m", "feat deep indent"]);

        run_git(&repo_dir, &["checkout", "main"]);
        write_file(
            &repo_dir.join("app.py"),
            "def f(flag):\n    if flag:\n    return 1\n",
        );
        run_git(&repo_dir, &["add", "app.py"]);
        run_git(&repo_dir, &["commit", "-m", "main dedent"]);

        run_git_expect_conflict(&repo_dir, &["merge", "feat/indent"]);
        let state = probe_repo_state(&repo_dir).expect("probe py indent conflict");

        // Offline with NO LLM configured -> must bail out and fail rather than guessing
        let offline_cfg = TsugiConfig {
            auto_detect_verify_cmd: false,
            ..Default::default()
        };
        let vault = open_isolated_vault(&tmp);
        let offline_err =
            resolve_and_verify_batch(&repo_dir, &state, &state.conflicts, &vault, &offline_cfg);
        assert!(
            offline_err.is_err(),
            "Python indentation conflict must bail out of deterministic handler"
        );
    }

    // 3C. String-literal spacing conflict (.rs) must NOT falsely resolve deterministically
    {
        let tmp = TempDir::new().expect("tempdir");
        let repo_dir = tmp.path().join("str_ws");
        std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
        init_git_repo(&repo_dir);

        write_file(
            &repo_dir.join("src/msg.rs"),
            "pub fn msg() -> &'static str {\n    \"hello world\"\n}\n",
        );
        run_git(&repo_dir, &["add", "src/msg.rs"]);
        run_git(&repo_dir, &["commit", "-m", "base"]);

        run_git(&repo_dir, &["checkout", "-b", "feat/str"]);
        write_file(
            &repo_dir.join("src/msg.rs"),
            "pub fn msg() -> &'static str {\n    \"hello   world\"\n}\n",
        );
        run_git(&repo_dir, &["add", "src/msg.rs"]);
        run_git(&repo_dir, &["commit", "-m", "feat spaces inside string"]);

        run_git(&repo_dir, &["checkout", "main"]);
        write_file(
            &repo_dir.join("src/msg.rs"),
            "pub fn msg() -> &'static str {\n    \"hello  world\"\n}\n",
        );
        run_git(&repo_dir, &["add", "src/msg.rs"]);
        run_git(&repo_dir, &["commit", "-m", "main two spaces inside string"]);

        run_git_expect_conflict(&repo_dir, &["merge", "feat/str"]);
        let state = probe_repo_state(&repo_dir).expect("probe string literal conflict");

        let offline_cfg = TsugiConfig {
            auto_detect_verify_cmd: false,
            ..Default::default()
        };
        let vault = open_isolated_vault(&tmp);
        let offline_err =
            resolve_and_verify_batch(&repo_dir, &state, &state.conflicts, &vault, &offline_cfg);
        assert!(
            offline_err.is_err(),
            "String-literal spacing conflict must bail out to LLM"
        );
    }
}

#[test]
fn phase3_deterministic_import_order_resolution_and_collision_bailout() {
    // 3D. Pure non-colliding .rs `use` additions/reordering resolve with 0 LLM calls
    {
        let tmp = TempDir::new().expect("tempdir");
        let repo_dir = tmp.path().join("imports_ok");
        std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
        init_git_repo(&repo_dir);

        write_file(
            &repo_dir.join("src/imports.rs"),
            "use std::fmt;\nuse std::path::Path;\n\npub fn ok() {}\n",
        );
        run_git(&repo_dir, &["add", "src/imports.rs"]);
        run_git(&repo_dir, &["commit", "-m", "base"]);

        run_git(&repo_dir, &["checkout", "-b", "feat/imports"]);
        write_file(
            &repo_dir.join("src/imports.rs"),
            "use std::collections::HashMap;\nuse std::fmt;\nuse std::path::Path;\n\npub fn ok() {}\n",
        );
        run_git(&repo_dir, &["add", "src/imports.rs"]);
        run_git(&repo_dir, &["commit", "-m", "feat add HashMap"]);

        run_git(&repo_dir, &["checkout", "main"]);
        write_file(
            &repo_dir.join("src/imports.rs"),
            "use std::sync::Arc;\nuse std::fmt;\nuse std::path::Path;\n\npub fn ok() {}\n",
        );
        run_git(&repo_dir, &["add", "src/imports.rs"]);
        run_git(&repo_dir, &["commit", "-m", "main add Arc"]);

        run_git_expect_conflict(&repo_dir, &["merge", "feat/imports"]);
        let state = probe_repo_state(&repo_dir).expect("probe import conflict");

        let (trap_url, hits) = spawn_unused_http_server();
        let cfg = TsugiConfig {
            merge_api_base: Some(trap_url),
            merge_model: Some("gpt-4o".to_string()),
            auto_detect_verify_cmd: false,
            ..Default::default()
        };

        let vault = open_isolated_vault(&tmp);
        let result = resolve_and_verify_batch(&repo_dir, &state, &state.conflicts, &vault, &cfg)
            .expect("pure import-order conflict must resolve deterministically");

        assert_eq!(hits.load(Ordering::SeqCst), 0, "must make 0 LLM HTTP calls");
        assert_eq!(result.deterministic_files, vec!["src/imports.rs".to_string()]);
        let disk = std::fs::read_to_string(repo_dir.join("src/imports.rs")).unwrap();
        assert!(!contains_conflict_markers(&disk));
        assert!(disk.contains("use std::collections::HashMap;"));
        assert!(disk.contains("use std::sync::Arc;"));
        assert!(disk.contains("use std::fmt;"));
        assert!(disk.contains("use std::path::Path;"));

        let repo = git2::Repository::open(&repo_dir).unwrap();
        assert!(!repo.index().unwrap().has_conflicts());
    }

    // 3E. Colliding symbol binding (`use a::Foo;` vs `use b::Foo;`) MUST bail out
    {
        let tmp = TempDir::new().expect("tempdir");
        let repo_dir = tmp.path().join("imports_collide");
        std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
        init_git_repo(&repo_dir);

        write_file(
            &repo_dir.join("src/collide.rs"),
            "use std::fmt;\n\npub fn ok() {}\n",
        );
        run_git(&repo_dir, &["add", "src/collide.rs"]);
        run_git(&repo_dir, &["commit", "-m", "base"]);

        run_git(&repo_dir, &["checkout", "-b", "feat/b"]);
        write_file(
            &repo_dir.join("src/collide.rs"),
            "use b::Foo;\nuse std::fmt;\n\npub fn ok() {}\n",
        );
        run_git(&repo_dir, &["add", "src/collide.rs"]);
        run_git(&repo_dir, &["commit", "-m", "feat use b::Foo"]);

        run_git(&repo_dir, &["checkout", "main"]);
        write_file(
            &repo_dir.join("src/collide.rs"),
            "use a::Foo;\nuse std::fmt;\n\npub fn ok() {}\n",
        );
        run_git(&repo_dir, &["add", "src/collide.rs"]);
        run_git(&repo_dir, &["commit", "-m", "main use a::Foo"]);

        run_git_expect_conflict(&repo_dir, &["merge", "feat/b"]);
        let state = probe_repo_state(&repo_dir).expect("probe colliding import conflict");

        let offline_cfg = TsugiConfig {
            auto_detect_verify_cmd: false,
            ..Default::default()
        };
        let vault = open_isolated_vault(&tmp);
        let offline_err =
            resolve_and_verify_batch(&repo_dir, &state, &state.conflicts, &vault, &offline_cfg);
        assert!(
            offline_err.is_err(),
            "colliding symbol binding (`use a::Foo` vs `use b::Foo`) must bail out to LLM"
        );
    }
}

#[test]
fn phase3_lockfile_regeneration_fallback_and_safety_vault_rollback() {
    // 3F. Valid offline-generatable Cargo workspace regenerates Cargo.lock with 0 LLM calls
    {
        let tmp = TempDir::new().expect("tempdir");
        let repo_dir = tmp.path().join("lock_regen_ok");
        std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
        init_git_repo(&repo_dir);

        write_file(
            &repo_dir.join("Cargo.toml"),
            "[package]\nname = \"lock_regen\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        write_file(
            &repo_dir.join("Cargo.lock"),
            "# base lock\nversion = 3\n[[package]]\nname = \"lock_regen\"\nversion = \"0.1.0\"\n",
        );
        write_file(&repo_dir.join("src/lib.rs"), "pub fn ok() -> i32 { 1 }\n");
        run_git(&repo_dir, &["add", "."]);
        run_git(&repo_dir, &["commit", "-m", "base"]);

        run_git(&repo_dir, &["checkout", "-b", "feat/lock"]);
        write_file(
            &repo_dir.join("Cargo.lock"),
            "# feat lock\nversion = 3\n[[package]]\nname = \"lock_regen\"\nversion = \"0.2.0\"\n",
        );
        run_git(&repo_dir, &["add", "Cargo.lock"]);
        run_git(&repo_dir, &["commit", "-m", "feat lock"]);

        run_git(&repo_dir, &["checkout", "main"]);
        write_file(
            &repo_dir.join("Cargo.lock"),
            "# main lock\nversion = 3\n[[package]]\nname = \"lock_regen\"\nversion = \"0.1.1\"\n",
        );
        run_git(&repo_dir, &["add", "Cargo.lock"]);
        run_git(&repo_dir, &["commit", "-m", "main lock"]);

        run_git_expect_conflict(&repo_dir, &["merge", "feat/lock"]);
        let state = probe_repo_state(&repo_dir).expect("probe lock regen");
        assert_eq!(state.conflicts.len(), 1);

        let (trap_url, hits) = spawn_unused_http_server();
        let cfg = TsugiConfig {
            merge_api_base: Some(trap_url),
            merge_model: Some("gpt-4o".to_string()),
            auto_detect_verify_cmd: true,
            ..Default::default()
        };

        let vault = open_isolated_vault(&tmp);
        let result = resolve_and_verify_batch(&repo_dir, &state, &state.conflicts, &vault, &cfg)
            .expect("Cargo.lock regeneration should succeed without LLM");

        assert_eq!(hits.load(Ordering::SeqCst), 0);
        assert_eq!(result.lockfiles_handled, vec!["Cargo.lock".to_string()]);
        assert_eq!(result.lockfile_outcomes.len(), 1);
        assert!(
            result.lockfile_outcomes[0].regenerated,
            "expected regenerated=true for offline Cargo.lock: {:?}",
            result.lockfile_outcomes[0]
        );
        assert_eq!(
            result.lockfile_outcomes[0].command.as_deref(),
            Some("cargo generate-lockfile")
        );

        let lock_text = std::fs::read_to_string(repo_dir.join("Cargo.lock")).unwrap();
        assert!(!contains_conflict_markers(&lock_text));
        assert!(lock_text.contains("name = \"lock_regen\""));
        let repo = git2::Repository::open(&repo_dir).unwrap();
        assert!(!repo.index().unwrap().has_conflicts());
    }

    // 3G. Graceful fallback to marker-cleared clean lockfile when regeneration fails offline
    {
        let tmp = TempDir::new().expect("tempdir");
        let repo_dir = tmp.path().join("lock_regen_fallback");
        std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
        init_git_repo(&repo_dir);

        // Non-existent path dependency ensures `cargo generate-lockfile` fails deterministically offline
        write_file(
            &repo_dir.join("Cargo.toml"),
            "[package]\nname = \"lock_fb\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nmissing_dep = { path = \"../missing_dep_xyz_never_exists\" }\n",
        );
        write_file(
            &repo_dir.join("Cargo.lock"),
            "# base\nversion = 3\n[[package]]\nname = \"lock_fb\"\nversion = \"0.1.0\"\n",
        );
        run_git(&repo_dir, &["add", "."]);
        run_git(&repo_dir, &["commit", "-m", "base"]);

        run_git(&repo_dir, &["checkout", "-b", "feat/fb"]);
        write_file(
            &repo_dir.join("Cargo.lock"),
            "# feat\nversion = 3\n[[package]]\nname = \"lock_fb\"\nversion = \"0.2.0\"\n",
        );
        run_git(&repo_dir, &["add", "Cargo.lock"]);
        run_git(&repo_dir, &["commit", "-m", "feat"]);

        run_git(&repo_dir, &["checkout", "main"]);
        write_file(
            &repo_dir.join("Cargo.lock"),
            "# main\nversion = 3\n[[package]]\nname = \"lock_fb\"\nversion = \"0.1.1\"\n",
        );
        run_git(&repo_dir, &["add", "Cargo.lock"]);
        run_git(&repo_dir, &["commit", "-m", "main"]);

        run_git_expect_conflict(&repo_dir, &["merge", "feat/fb"]);
        let state = probe_repo_state(&repo_dir).expect("probe fallback lockfile");

        let (trap_url, hits) = spawn_unused_http_server();
        let cfg = TsugiConfig {
            merge_api_base: Some(trap_url),
            merge_model: Some("gpt-4o".to_string()),
            auto_detect_verify_cmd: false,
            ..Default::default()
        };

        let vault = open_isolated_vault(&tmp);
        let result = resolve_and_verify_batch(&repo_dir, &state, &state.conflicts, &vault, &cfg)
            .expect("lockfile regeneration failure must gracefully fall back to marker-cleared backup");

        assert_eq!(hits.load(Ordering::SeqCst), 0);
        assert_eq!(result.lockfiles_handled, vec!["Cargo.lock".to_string()]);
        assert_eq!(result.lockfile_outcomes.len(), 1);
        assert!(
            !result.lockfile_outcomes[0].regenerated,
            "expected fallback regenerated=false when cargo generate-lockfile fails"
        );
        let lock_text = std::fs::read_to_string(repo_dir.join("Cargo.lock")).unwrap();
        assert!(!contains_conflict_markers(&lock_text));
        assert!(lock_text.contains("# main"));
        let repo = git2::Repository::open(&repo_dir).unwrap();
        assert!(!repo.index().unwrap().has_conflicts());
    }

    // 3H. Atomic SafetyVault rollback restores original conflicted Cargo.lock if verification fails
    {
        let tmp = TempDir::new().expect("tempdir");
        let repo_dir = tmp.path().join("lock_rollback");
        std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
        init_git_repo(&repo_dir);

        write_file(
            &repo_dir.join("Cargo.toml"),
            "[package]\nname = \"lock_rb\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        write_file(
            &repo_dir.join("Cargo.lock"),
            "# base\nversion = 3\n[[package]]\nname = \"lock_rb\"\nversion = \"0.1.0\"\n",
        );
        write_file(&repo_dir.join("src/lib.rs"), "pub fn ok() -> i32 { 1 }\n");
        run_git(&repo_dir, &["add", "."]);
        run_git(&repo_dir, &["commit", "-m", "base"]);

        run_git(&repo_dir, &["checkout", "-b", "feat/rb"]);
        write_file(
            &repo_dir.join("Cargo.lock"),
            "# feat\nversion = 3\n[[package]]\nname = \"lock_rb\"\nversion = \"0.2.0\"\n",
        );
        write_file(&repo_dir.join("src/lib.rs"), "pub fn ok() -> i32 { 2 }\n");
        run_git(&repo_dir, &["add", "Cargo.lock", "src/lib.rs"]);
        run_git(&repo_dir, &["commit", "-m", "feat"]);

        run_git(&repo_dir, &["checkout", "main"]);
        write_file(
            &repo_dir.join("Cargo.lock"),
            "# main\nversion = 3\n[[package]]\nname = \"lock_rb\"\nversion = \"0.1.1\"\n",
        );
        write_file(&repo_dir.join("src/lib.rs"), "pub fn ok() -> i32 { 3 }\n");
        run_git(&repo_dir, &["add", "Cargo.lock", "src/lib.rs"]);
        run_git(&repo_dir, &["commit", "-m", "main"]);

        run_git_expect_conflict(&repo_dir, &["merge", "feat/rb"]);
        let orig_lock = std::fs::read_to_string(repo_dir.join("Cargo.lock")).unwrap();
        let orig_lib = std::fs::read_to_string(repo_dir.join("src/lib.rs")).unwrap();
        assert!(contains_conflict_markers(&orig_lock));
        assert!(contains_conflict_markers(&orig_lib));

        let state = probe_repo_state(&repo_dir).expect("probe rollback lockfile");
        let responses = vec![
            // Synthesize broken src/lib.rs -> cargo check fails
            openai_tool_call_response(
                "rb_s1",
                "submit_merge_resolution",
                json!({
                    "rationale": "Broken synthesis",
                    "resolved_code": "pub fn ok() -> NO_SUCH_TYPE { 1 }\n"
                }),
            ),
            // Repair iter 1 & 2 do nothing
            openai_tool_call_response("rb_r1", "finish_repair", json!({ "summary": "noop 1" })),
            openai_tool_call_response("rb_r2", "finish_repair", json!({ "summary": "noop 2" })),
        ];
        let (base_url, _hits, handle) = spawn_mock_http_server(responses);
        let cfg = TsugiConfig {
            merge_api_base: Some(base_url),
            merge_model: Some("gpt-4o".to_string()),
            auto_detect_verify_cmd: true,
            max_repair_iterations: 2,
            ..Default::default()
        };

        let vault = open_isolated_vault(&tmp);
        let err = resolve_and_verify_batch(&repo_dir, &state, &state.conflicts, &vault, &cfg)
            .expect_err("failed verification must trigger SafetyVault rollback");
        assert!(matches!(err, TsugiError::ExecutionFailed { .. }));
        let _ = handle.join();

        assert_eq!(
            std::fs::read_to_string(repo_dir.join("Cargo.lock")).unwrap(),
            orig_lock,
            "Cargo.lock conflict markers must be atomically restored on rollback"
        );
        assert_eq!(
            std::fs::read_to_string(repo_dir.join("src/lib.rs")).unwrap(),
            orig_lib
        );
        let repo = git2::Repository::open(&repo_dir).unwrap();
        assert!(repo.index().unwrap().has_conflicts());
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 4. Dynamic Budgets & 1.5B Regression Protection
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn phase3_dynamic_budgets_matrix_and_1_5b_regression_protection() {
    // 1. CPU 1.5B default regime (must preserve exact Phase 1 + 2 defaults)
    let default_cfg = TsugiConfig::default();
    assert!(!is_stronger_local_model(&default_cfg));
    let b_default = resolve_inference_budgets(&InferenceRoute::Local1_5B, &default_cfg);
    assert_eq!(b_default.context_tokens, 2048);
    assert_eq!(b_default.plan_generation_tokens, 384);
    assert_eq!(b_default.merge_generation_tokens, 512);
    assert_eq!(b_default.split_generation_tokens, 768);
    assert_eq!(b_default.explain_generation_tokens, 256);
    assert_eq!(b_default.max_agent_steps, 4);
    assert_eq!(b_default.max_recovery_steps, 3);
    assert_eq!(b_default.fact_sheet_char_limit, 4500);
    assert_eq!(b_default.explain_fact_sheet_char_limit, 2000);
    assert_eq!(b_default.inspect_char_limit, 1200);
    assert_eq!(b_default.history_limit, 3);
    assert_eq!(b_default.observation_limit, 5);
    assert_eq!(b_default.hunk_context_lines, 15);
    assert_eq!(b_default.hunk_snippet_char_limit, 1200);
    assert_eq!(b_default.split_max_files, 30);
    assert_eq!(b_default.split_prompt_char_limit, 3600);
    assert_eq!(b_default.split_preview_lines, 2);
    assert!(!b_default.use_expanded_fact_sheet);

    // 1.5B step count clamp <= 6 even when max_agent_steps is raised
    let mut clamped_1_5b = TsugiConfig {
        max_agent_steps: 20,
        ..Default::default()
    };
    let b_clamped = resolve_inference_budgets(&InferenceRoute::Local1_5B, &clamped_1_5b);
    assert_eq!(b_clamped.max_agent_steps, 6);

    // 2. Stronger local model (`max_context_tokens = 16384`, `max_agent_steps = 8`)
    clamped_1_5b.max_context_tokens = 16_384;
    clamped_1_5b.max_generation_tokens = 2048;
    clamped_1_5b.max_agent_steps = 8;
    assert!(is_stronger_local_model(&clamped_1_5b));
    let b_strong = resolve_inference_budgets(&InferenceRoute::Local1_5B, &clamped_1_5b);
    assert_eq!(b_strong.context_tokens, 16_384);
    assert_eq!(b_strong.plan_generation_tokens, 2048);
    assert_eq!(b_strong.merge_generation_tokens, 2048);
    assert_eq!(b_strong.max_agent_steps, 8);
    assert_eq!(b_strong.max_recovery_steps, 6);
    assert_eq!(b_strong.inspect_char_limit, 8192);
    assert_eq!(b_strong.history_limit, 6);
    assert_eq!(b_strong.observation_limit, 10);
    assert!(b_strong.use_expanded_fact_sheet);

    // 3. Escalated API endpoint
    let endpoint = EscalatedEndpoint {
        base_url: "http://127.0.0.1:9999".to_string(),
        model: "gpt-4o".to_string(),
        protocol: BackendProtocol::OpenAiCompatible,
        api_key_env: None,
        inline_api_key: None,
        context_tokens: 32_768,
        generation_tokens: 4096,
        max_agent_steps: 12,
        source_is_merge_config: true,
    };
    let b_esc = resolve_inference_budgets(&InferenceRoute::Escalated(endpoint), &default_cfg);
    assert_eq!(b_esc.context_tokens, 32_768);
    assert_eq!(b_esc.plan_generation_tokens, 4096);
    assert_eq!(b_esc.merge_generation_tokens, 4096);
    assert_eq!(b_esc.split_generation_tokens, 4096);
    assert_eq!(b_esc.explain_generation_tokens, 4096);
    assert_eq!(b_esc.max_agent_steps, 12);
    assert_eq!(b_esc.max_recovery_steps, 8);
    assert_eq!(b_esc.inspect_char_limit, 16_384);
    assert_eq!(b_esc.history_limit, 10);
    assert_eq!(b_esc.observation_limit, 16);
    assert_eq!(b_esc.whole_file_escalation_max_chars, 24_576);
    assert!(b_esc.use_expanded_fact_sheet);
}

struct InspectLoopStub {
    step_calls: Arc<AtomicUsize>,
    seen_obs_lengths: Arc<Mutex<Vec<usize>>>,
}

impl InspectLoopStub {
    fn new() -> Self {
        Self {
            step_calls: Arc::new(AtomicUsize::new(0)),
            seen_obs_lengths: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl InferenceBackend for InspectLoopStub {
    fn is_ready(&self, _config: &TsugiConfig) -> bool {
        true
    }

    fn generate_plan(
        &self,
        _state: &RepoState,
        _user_intent: &str,
        _config: &TsugiConfig,
    ) -> Result<ResolutionPlan, TsugiError> {
        Ok(ResolutionPlan {
            root_cause: "Final fallback plan".to_string(),
            risk_tier: RiskTier::ReadOnly,
            execution_steps: vec![ExecutionStep {
                cmd: "git status".to_string(),
                explanation: "Check status".to_string(),
                requires_confirmation: false,
            }],
            rollback_cmd: "git status".to_string(),
            source: PlanSource::LlmPrimary,
            confidence: 0.9,
        })
    }

    fn next_agent_step(
        &self,
        _state: &RepoState,
        _user_intent: &str,
        observations: &[AgentObservation],
        _history: &[SessionTurn],
        _config: &TsugiConfig,
    ) -> Result<AgentDecision, TsugiError> {
        self.step_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(last) = observations.last() {
            self.seen_obs_lengths
                .lock()
                .expect("lock")
                .push(last.output.chars().count());
        }
        Ok(AgentDecision::Inspect {
            thought: "Keep inspecting big.txt".to_string(),
            cmds: vec!["git show HEAD:big.txt".to_string()],
        })
    }
}

#[test]
fn phase3_1_5b_plan_agentic_step_and_inspect_caps_vs_escalated_explain_split() {
    let tmp = TempDir::new().expect("tempdir");
    let repo_dir = tmp.path().join("budget_repo");
    std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
    init_git_repo(&repo_dir);

    let mut big_content = String::new();
    for i in 0..90 {
        big_content.push_str(&format!("line_{i:03}_0123456789abcdefghijklmnopqrstuvwxyz\n"));
    }
    assert!(big_content.len() > 3500);
    write_file(&repo_dir.join("big.txt"), &big_content);
    run_git(&repo_dir, &["add", "big.txt"]);
    run_git(&repo_dir, &["commit", "-m", "add big.txt"]);

    // 4A. CPU 1.5B path clamps agent steps <= 6 and caps inspect output at 1200 chars
    {
        let stub = InspectLoopStub::new();
        let calls = Arc::clone(&stub.step_calls);
        let obs_lens = Arc::clone(&stub.seen_obs_lengths);
        let cfg = TsugiConfig {
            max_context_tokens: 2048,
            max_agent_steps: 20, // must clamp to 6 on 1.5B
            ..Default::default()
        };
        let vault = open_isolated_vault(&tmp);
        let engine = TsugiEngine::with_components(cfg, vault, Box::new(stub));

        let outcome = engine
            .plan_agentic(&repo_dir, "inspect big.txt and check status", &[])
            .expect("1.5B plan_agentic");
        match outcome {
            AgentPlanOutcome::Ready { observations, .. } => {
                assert_eq!(calls.load(Ordering::SeqCst), 6);
                assert_eq!(observations.len(), 6);
                for obs in &observations {
                    assert_eq!(obs.output.chars().count(), 1200);
                }
                assert!(obs_lens.lock().unwrap().iter().all(|&l| l == 1200));
            }
            other => panic!("expected Ready, got {other:?}"),
        }
    }

    // 4B. Stronger local model (`max_context_tokens = 16384`, `max_agent_steps = 8`) runs 8 steps
    // and preserves >1200 chars per observation
    {
        let stub = InspectLoopStub::new();
        let calls = Arc::clone(&stub.step_calls);
        let cfg = TsugiConfig {
            max_context_tokens: 16_384,
            max_agent_steps: 8,
            ..Default::default()
        };
        let vault = open_isolated_vault(&tmp);
        let engine = TsugiEngine::with_components(cfg, vault, Box::new(stub));

        let outcome = engine
            .plan_agentic(&repo_dir, "inspect big.txt and check status", &[])
            .expect("stronger local plan_agentic");
        match outcome {
            AgentPlanOutcome::Ready { observations, .. } => {
                assert_eq!(calls.load(Ordering::SeqCst), 8);
                assert_eq!(observations.len(), 8);
                assert!(
                    observations[0].output.chars().count() > 3000,
                    "stronger local budget must not truncate at 1200 chars"
                );
            }
            other => panic!("expected Ready, got {other:?}"),
        }
    }

    // 4C. Escalated `explain_command` and `split_with_llm` receive dynamic escalated budgets
    let state = probe_repo_state(&repo_dir).expect("probe repo state");
    let split_json = json!({
        "summary": "Update big file",
        "commits": [{
            "commit_type": "feat",
            "scope": "core",
            "message": "feat(core): update big file",
            "explanation": "Single cohesive change",
            "files": ["big.txt"]
        }]
    })
    .to_string();

    let (base_url, hits, handle) = spawn_mock_http_server(vec![
        openai_text_response("Applies the commit range cleanly onto the target base."),
        openai_text_response(&split_json),
    ]);

    let esc_cfg = TsugiConfig {
        openai_api_base: Some(base_url),
        openai_model: Some("gpt-4o".to_string()),
        ..Default::default()
    };

    // Custom git command not in static catalog so explain_command hits LLM
    let explanation = explain_command("git range-diff origin/main...HEAD", Some(&state), &esc_cfg)
        .expect("escalated explain_command");
    assert!(explanation.contains("target base"));

    let diff_preview = (1..=10)
        .map(|i| format!("+line_{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let split_plan = split_with_llm(
        &[ChangedFile {
            path: "big.txt".to_string(),
            status: FileDeltaStatus::Modified,
            additions: 10,
            deletions: 0,
            diff_preview,
        }],
        &esc_cfg,
    )
    .expect("escalated split_with_llm");
    assert_eq!(split_plan.commits.len(), 1);
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    let captured = handle.join().expect("join mock server");
    assert_eq!(captured.len(), 2);

    // Explain request gets escalated generation tokens (4096, not 256) and no ChatML
    assert_eq!(captured[0].body["max_tokens"], json!(4096));
    assert!(!captured[0].body.to_string().contains("<|im_start|>"));

    // Split request gets escalated generation tokens (4096) and >2 diff preview lines
    assert_eq!(captured[1].body["max_tokens"], json!(4096));
    let split_prompt = extract_prompt_text_from_openai_body(&captured[1].body);
    assert!(
        split_prompt.contains("+line_8"),
        "escalated split must include >2 diff preview lines, got: {split_prompt}"
    );
    assert!(!captured[1].body.to_string().contains("<|im_start|>"));
}
