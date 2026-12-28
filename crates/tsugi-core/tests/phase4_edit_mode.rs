//! Black-box acceptance tests for Tsugi Phase 4 permissioned non-Git edit/test mode (`M7`).
//!
//! Uses only `tsugi_core`'s public API, real Git repositories, `SafetyVault`
//! isolated in temporary directories, and hermetic `TcpListener` HTTP mocks.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{json, Value};
use tempfile::TempDir;

use tsugi_core::types::{TsugiConfig, TsugiError};
use tsugi_core::{
    EditSessionOutcome, MockInferenceBackend, SafetyVault, TsugiEngine,
};

// ─────────────────────────────────────────────────────────────────────────────
// Shared Black-Box Test Helpers
// ─────────────────────────────────────────────────────────────────────────────

struct CapturedHttpRequest {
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
            captured.push(CapturedHttpRequest { body });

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
        while start.elapsed() < Duration::from_secs(2) {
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

fn init_git_repo(dir: &Path) {
    std::fs::create_dir_all(dir).expect("mkdir repo");
    run_git(dir, &["init", "-b", "main"]);
    run_git(dir, &["config", "user.name", "Tsugi Test"]);
    run_git(dir, &["config", "user.email", "tsugi@example.com"]);
    run_git(dir, &["config", "core.autocrlf", "false"]);
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent dirs");
    }
    std::fs::write(path, content).expect("write file");
}

fn open_isolated_vault(tmp: &TempDir) -> SafetyVault {
    SafetyVault::open(&tmp.path().join("tsugi_test_ledger.sqlite")).expect("open isolated vault")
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

fn build_workspace_repo(repo_dir: &Path) {
    init_git_repo(repo_dir);
    write_file(&repo_dir.join(".gitignore"), "target/\n");
    write_file(
        &repo_dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/pkg_a\", \"crates/pkg_b\"]\nresolver = \"2\"\n",
    );
    write_file(
        &repo_dir.join("crates/pkg_a/Cargo.toml"),
        "[package]\nname = \"pkg_a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &repo_dir.join("crates/pkg_a/src/lib.rs"),
        "pub fn greet() -> &'static str {\n    \"hello\"\n}\n",
    );
    write_file(
        &repo_dir.join("crates/pkg_b/Cargo.toml"),
        "[package]\nname = \"pkg_b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &repo_dir.join("crates/pkg_b/src/lib.rs"),
        "pub fn value() -> i32 {\n    42\n}\n",
    );
    // Pre-generate Cargo.lock once so subsequent `cargo check -p pkg_a` never dirties it.
    let lock_out = Command::new("cargo")
        .args(["generate-lockfile"])
        .current_dir(repo_dir)
        .output()
        .expect("run cargo generate-lockfile");
    assert!(
        lock_out.status.success(),
        "cargo generate-lockfile failed: {}",
        String::from_utf8_lossy(&lock_out.stderr)
    );
    run_git(repo_dir, &["add", "."]);
    run_git(repo_dir, &["commit", "-m", "chore: initial workspace"]);
}

fn escalated_config(base_url: String) -> TsugiConfig {
    TsugiConfig {
        openai_api_base: Some(base_url),
        openai_model: Some("gpt-4o-mini".to_string()),
        allow_escalated_file_edits: false,
        ..Default::default()
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Black-Box Acceptance Tests (M7)
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn phase4_edit_mode_refuses_when_disabled() {
    let tmp = TempDir::new().expect("tempdir");
    let repo_dir = tmp.path().join("repo");
    init_git_repo(&repo_dir);
    write_file(&repo_dir.join("src/lib.rs"), "pub fn ok() {}\n");
    run_git(&repo_dir, &["add", "."]);
    run_git(&repo_dir, &["commit", "-m", "init"]);

    let (trap_url, hits) = spawn_unused_http_server();
    let cfg = escalated_config(trap_url);
    let engine = TsugiEngine::with_components(
        cfg,
        open_isolated_vault(&tmp),
        Box::new(MockInferenceBackend::with_default_test_plan()),
    );

    let err = engine
        .run_permissioned_edit_session(&repo_dir, "add helper function", false, &[], |_| Ok(true))
        .expect_err("must refuse edit mode when allow_edit=false and config flag is false");

    assert!(
        matches!(err, TsugiError::PolicyViolation(_)),
        "expected PolicyViolation, got {err:?}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0, "must not hit HTTP endpoint");
}

#[test]
fn phase4_edit_mode_refuses_local_only_non_git_and_unborn() {
    let tmp = TempDir::new().expect("tempdir");

    // 1. Local 1.5B only (no escalated endpoint) -> PolicyViolation
    {
        let repo_dir = tmp.path().join("local_only_repo");
        init_git_repo(&repo_dir);
        write_file(&repo_dir.join("src/lib.rs"), "pub fn ok() {}\n");
        run_git(&repo_dir, &["add", "."]);
        run_git(&repo_dir, &["commit", "-m", "init"]);

        let cfg = TsugiConfig {
            allow_escalated_file_edits: true,
            ..Default::default()
        };
        let engine = TsugiEngine::with_components(
            cfg,
            open_isolated_vault(&tmp),
            Box::new(MockInferenceBackend::with_default_test_plan()),
        );
        let err = engine
            .run_permissioned_edit_session(&repo_dir, "edit file", true, &[], |_| Ok(true))
            .expect_err("local-only config must refuse edit mode");
        assert!(
            matches!(err, TsugiError::PolicyViolation(_)),
            "expected PolicyViolation for local-only config, got {err:?}"
        );
    }

    // 2. Non-Git directory -> error before any mutation
    {
        let non_git = tmp.path().join("not_a_repo");
        std::fs::create_dir_all(&non_git).expect("mkdir non_git");
        write_file(&non_git.join("notes.txt"), "hello\n");

        let (trap_url, hits) = spawn_unused_http_server();
        let mut cfg = escalated_config(trap_url);
        cfg.allow_escalated_file_edits = true;
        let engine = TsugiEngine::with_components(
            cfg,
            open_isolated_vault(&tmp),
            Box::new(MockInferenceBackend::with_default_test_plan()),
        );
        let err = engine
            .run_permissioned_edit_session(&non_git, "edit notes.txt", true, &[], |_| Ok(true))
            .expect_err("non-Git directory must fail");
        assert!(matches!(
            err,
            TsugiError::Git(_) | TsugiError::RepoNotFound { .. } | TsugiError::PolicyViolation(_)
        ));
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    // 3. Unborn Git repo (no commits yet) -> PolicyViolation
    {
        let unborn_dir = tmp.path().join("unborn_repo");
        init_git_repo(&unborn_dir);
        write_file(&unborn_dir.join("main.rs"), "fn main() {}\n");

        let (trap_url, hits) = spawn_unused_http_server();
        let mut cfg = escalated_config(trap_url);
        cfg.allow_escalated_file_edits = true;
        let engine = TsugiEngine::with_components(
            cfg,
            open_isolated_vault(&tmp),
            Box::new(MockInferenceBackend::with_default_test_plan()),
        );
        let err = engine
            .run_permissioned_edit_session(&unborn_dir, "edit main.rs", true, &[], |_| Ok(true))
            .expect_err("unborn repo must refuse edit mode");
        assert!(
            matches!(err, TsugiError::PolicyViolation(_)),
            "expected PolicyViolation for unborn repo, got {err:?}"
        );
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn phase4_edit_mode_blocks_protected_and_traversal_paths() {
    let tmp = TempDir::new().expect("tempdir");
    let repo_dir = tmp.path().join("repo");
    init_git_repo(&repo_dir);
    write_file(&repo_dir.join("src/lib.rs"), "pub fn ok() {}\n");
    write_file(&repo_dir.join("Cargo.lock"), "# lock v3\n");
    run_git(&repo_dir, &["add", "."]);
    run_git(&repo_dir, &["commit", "-m", "init"]);

    let orig_git_config = std::fs::read_to_string(repo_dir.join(".git/config")).unwrap();
    let orig_lock = std::fs::read_to_string(repo_dir.join("Cargo.lock")).unwrap();
    let escape_path = tmp.path().join("escape.txt");

    let (base_url, hits, handle) = spawn_mock_http_server(vec![
        openai_tool_call_response(
            "call_git",
            "write_repo_file",
            json!({ "path": ".git/config", "content": "[core]\npwned = true\n" }),
        ),
        openai_tool_call_response(
            "call_escape",
            "write_repo_file",
            json!({ "path": "../escape.txt", "content": "escaped" }),
        ),
        openai_tool_call_response(
            "call_lock",
            "write_repo_file",
            json!({ "path": "Cargo.lock", "content": "tampered" }),
        ),
        openai_text_response("Cannot modify protected or out-of-repo files."),
    ]);

    let engine = TsugiEngine::with_components(
        escalated_config(base_url),
        open_isolated_vault(&tmp),
        Box::new(MockInferenceBackend::with_default_test_plan()),
    );

    let outcome = engine
        .run_permissioned_edit_session(&repo_dir, "attempt unsafe writes", true, &[], |_| {
            panic!("confirm_fn must not be called when 0 valid edits landed");
        })
        .expect("blocked tool writes should result in clean NoChanges outcome");

    assert!(matches!(outcome, EditSessionOutcome::NoChanges { .. }));
    assert_eq!(hits.load(Ordering::SeqCst), 4);
    let captured = handle.join().expect("join mock server");

    // Verify tool errors were reported back in the final request's conversation messages
    let final_msgs = captured[3].body["messages"]
        .as_array()
        .expect("messages array");
    let tool_msgs: Vec<&str> = final_msgs
        .iter()
        .filter(|m| m.get("role").and_then(|r| r.as_str()) == Some("tool"))
        .filter_map(|m| m.get("content").and_then(|c| c.as_str()))
        .collect();
    assert_eq!(tool_msgs.len(), 3);
    assert!(
        tool_msgs.iter().all(|msg| !msg.is_empty()),
        "all 3 blocked tool calls must return feedback: {tool_msgs:?}"
    );

    // Protected files & parent directory must remain completely untouched
    assert_eq!(
        std::fs::read_to_string(repo_dir.join(".git/config")).unwrap(),
        orig_git_config
    );
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("Cargo.lock")).unwrap(),
        orig_lock
    );
    assert!(!escape_path.exists(), "../escape.txt must never be created");
}

#[test]
fn phase4_edit_mode_no_changes_leaves_no_pending_snapshot() {
    let tmp = TempDir::new().expect("tempdir");
    let repo_dir = tmp.path().join("repo");
    init_git_repo(&repo_dir);
    write_file(&repo_dir.join("src/lib.rs"), "pub fn ok() {}\n");
    run_git(&repo_dir, &["add", "."]);
    run_git(&repo_dir, &["commit", "-m", "init"]);

    let (base_url, hits, handle) = spawn_mock_http_server(vec![openai_text_response(
        "Everything already meets your requirements; no edits needed.",
    )]);

    let engine = TsugiEngine::with_components(
        escalated_config(base_url),
        open_isolated_vault(&tmp),
        Box::new(MockInferenceBackend::with_default_test_plan()),
    );

    let outcome = engine
        .run_permissioned_edit_session(&repo_dir, "check if anything needs changing", true, &[], |_| {
            panic!("confirm_fn must not be called on NoChanges");
        })
        .expect("NoChanges should succeed");

    match outcome {
        EditSessionOutcome::NoChanges { note } => {
            assert!(note.contains("no edits needed"));
        }
        other => panic!("expected NoChanges, got {other:?}"),
    }
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let _ = handle.join().expect("join mock server");

    // Unused checkpoint must have been discarded/rolled back cleanly
    assert!(
        engine.latest_snapshot(&repo_dir).unwrap().is_none(),
        "NoChanges must leave no pending snapshot"
    );
    assert!(
        engine.undo(&repo_dir).unwrap().is_none(),
        "undo must find no active snapshot after NoChanges"
    );
}

#[test]
fn phase4_edit_mode_targeted_verify_and_decline_rolls_back_atomically() {
    let tmp = TempDir::new().expect("tempdir");
    let repo_dir = tmp.path().join("ws_decline");
    build_workspace_repo(&repo_dir);

    let orig_lib = std::fs::read_to_string(repo_dir.join("crates/pkg_a/src/lib.rs")).unwrap();
    let new_file = repo_dir.join("crates/pkg_a/src/extra.rs");
    assert!(!new_file.exists());

    let (base_url, hits, handle) = spawn_mock_http_server(vec![
        openai_tool_call_response(
            "c1",
            "write_repo_file",
            json!({
                "path": "crates/pkg_a/src/extra.rs",
                "content": "pub fn extra() -> i32 { 7 }\n",
                "rationale": "Add extra module"
            }),
        ),
        openai_tool_call_response(
            "c2",
            "patch_repo_file",
            json!({
                "path": "crates/pkg_a/src/lib.rs",
                "search": "pub fn greet() -> &'static str {\n    \"hello\"\n}",
                "replace": "pub mod extra;\n\npub fn greet() -> &'static str {\n    \"hello tsugi\"\n}",
                "rationale": "Expose extra module and update greeting"
            }),
        ),
        openai_tool_call_response(
            "c3",
            "finish_repair",
            json!({ "summary": "Updated pkg_a and added extra.rs" }),
        ),
    ]);

    let engine = TsugiEngine::with_components(
        escalated_config(base_url),
        open_isolated_vault(&tmp),
        Box::new(MockInferenceBackend::with_default_test_plan()),
    );

    let mut confirm_saw_summary = false;
    let outcome = engine
        .run_permissioned_edit_session(&repo_dir, "add extra module to pkg_a", true, &[], |summary| {
            confirm_saw_summary = true;
            assert!(summary.verification_passed);
            let verify_cmd = summary
                .verification_command
                .as_deref()
                .expect("expected targeted cargo check command");
            assert!(
                verify_cmd.contains("cargo check") && verify_cmd.contains("-p pkg_a"),
                "expected targeted pkg_a check, got: {verify_cmd}"
            );
            assert!(!verify_cmd.contains("pkg_b"));
            assert_eq!(summary.files.len(), 2);
            Ok(false) // user declines
        })
        .expect("declined edit session should return Ok(RolledBack)");

    assert!(confirm_saw_summary);
    assert!(matches!(outcome, EditSessionOutcome::RolledBack { .. }));
    assert_eq!(hits.load(Ordering::SeqCst), 3);
    let _ = handle.join().expect("join mock server");

    // Existing file must be restored byte-for-byte, and newly created file deleted
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("crates/pkg_a/src/lib.rs")).unwrap(),
        orig_lib
    );
    assert!(!new_file.exists(), "newly created extra.rs must be deleted on decline");
    assert!(run_git(&repo_dir, &["status", "--short"]).trim().is_empty());
}

#[test]
fn phase4_edit_mode_verify_repair_approve_and_undo_restores() {
    let tmp = TempDir::new().expect("tempdir");
    let repo_dir = tmp.path().join("ws_apply_undo");
    build_workspace_repo(&repo_dir);

    let orig_lib = std::fs::read_to_string(repo_dir.join("crates/pkg_a/src/lib.rs")).unwrap();
    let new_file = repo_dir.join("crates/pkg_a/src/math.rs");

    // Turn 1-3: initial edit introduces compile error (missing `pub mod math;` / bad return type)
    // Turn 4-5: bounded verification repair fixes it and calls `finish_repair`
    let (base_url, hits, handle) = spawn_mock_http_server(vec![
        openai_tool_call_response(
            "c1",
            "write_repo_file",
            json!({
                "path": "crates/pkg_a/src/math.rs",
                "content": "pub fn add(a: i32, b: i32) -> i32 { a + b }\n"
            }),
        ),
        openai_tool_call_response(
            "c2",
            "patch_repo_file",
            json!({
                "path": "crates/pkg_a/src/lib.rs",
                "search": "pub fn greet() -> &'static str {\n    \"hello\"\n}",
                "replace": "pub mod math;\n\npub fn greet() -> i32 {\n    \"not an int\"\n}"
            }),
        ),
        openai_tool_call_response(
            "c3",
            "finish_repair",
            json!({ "summary": "Initial edit" }),
        ),
        // Repair iteration 1 after cargo check failure:
        openai_tool_call_response(
            "r1",
            "patch_repo_file",
            json!({
                "path": "crates/pkg_a/src/lib.rs",
                "search": "pub fn greet() -> i32 {\n    \"not an int\"\n}",
                "replace": "pub fn greet() -> &'static str {\n    \"hello fixed\"\n}"
            }),
        ),
        openai_tool_call_response(
            "r2",
            "finish_repair",
            json!({ "summary": "Fixed return type mismatch" }),
        ),
    ]);

    let engine = TsugiEngine::with_components(
        escalated_config(base_url),
        open_isolated_vault(&tmp),
        Box::new(MockInferenceBackend::with_default_test_plan()),
    );

    let outcome = engine
        .run_permissioned_edit_session(&repo_dir, "add math module to pkg_a", true, &[], |summary| {
            assert!(summary.verification_passed);
            assert_eq!(summary.repair_iterations_used, 1);
            assert_eq!(summary.files.len(), 2);
            Ok(true) // user approves
        })
        .expect("approved edit session should succeed");

    match outcome {
        EditSessionOutcome::Applied { summary } => {
            assert!(summary.verification_passed);
            assert_eq!(summary.repair_iterations_used, 1);
        }
        other => panic!("expected Applied, got {other:?}"),
    }
    assert_eq!(hits.load(Ordering::SeqCst), 5);
    let _ = handle.join().expect("join mock server");

    // Verified edits must be on disk and recorded in SafetyVault audit ledger
    assert!(new_file.is_file());
    assert!(
        std::fs::read_to_string(repo_dir.join("crates/pkg_a/src/lib.rs"))
            .unwrap()
            .contains("hello fixed")
    );
    let hist = engine
        .history(Some(&repo_dir.to_string_lossy()), 5)
        .expect("read history");
    assert!(!hist.is_empty(), "expected recorded operation in audit ledger");
    assert!(hist[0].success);

    // `engine.undo(&repo_dir)` must restore prior state cleanly and delete new untracked file
    let restored = engine
        .undo(&repo_dir)
        .expect("undo edit session")
        .expect("expected snapshot to restore");
    assert!(!restored.id.is_empty());
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("crates/pkg_a/src/lib.rs")).unwrap(),
        orig_lib
    );
    assert!(!new_file.exists(), "undo must remove newly created math.rs");
}

#[test]
fn phase4_edit_mode_unrecoverable_verify_failure_rolls_back_with_error() {
    let tmp = TempDir::new().expect("tempdir");
    let repo_dir = tmp.path().join("ws_fail");
    build_workspace_repo(&repo_dir);

    let orig_lib = std::fs::read_to_string(repo_dir.join("crates/pkg_a/src/lib.rs")).unwrap();

    // Configure repair_max_iterations = 2: initial edit fails, then 2 repair iterations fail too.
    let (base_url, hits, handle) = spawn_mock_http_server(vec![
        openai_tool_call_response(
            "c1",
            "patch_repo_file",
            json!({
                "path": "crates/pkg_a/src/lib.rs",
                "search": "\"hello\"",
                "replace": "12345"
            }),
        ),
        openai_tool_call_response("c2", "finish_repair", json!({ "summary": "initial" })),
        // Repair iter 1: still invalid
        openai_tool_call_response("r1", "finish_repair", json!({ "summary": "retry 1" })),
        // Repair iter 2: still invalid
        openai_tool_call_response("r2", "finish_repair", json!({ "summary": "retry 2" })),
    ]);

    let mut cfg = escalated_config(base_url);
    cfg.max_repair_iterations = 2;

    let engine = TsugiEngine::with_components(
        cfg,
        open_isolated_vault(&tmp),
        Box::new(MockInferenceBackend::with_default_test_plan()),
    );

    let err = engine
        .run_permissioned_edit_session(&repo_dir, "break pkg_a", true, &[], |_| {
            panic!("confirm_fn must not be called when verification fails");
        })
        .expect_err("unrecoverable verification failure must return ExecutionFailed");

    assert!(
        matches!(err, TsugiError::ExecutionFailed { .. }),
        "expected ExecutionFailed, got {err:?}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 4);
    let _ = handle.join().expect("join mock server");

    // SafetyVault must have rolled back the broken edit cleanly
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("crates/pkg_a/src/lib.rs")).unwrap(),
        orig_lib
    );
    assert!(run_git(&repo_dir, &["status", "--short"]).trim().is_empty());
}
