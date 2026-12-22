//! Black-box acceptance tests for Tsugi Phases 1 & 2 (R1–R5).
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

use tsugi_core::backend_client::select_inference_route;
use tsugi_core::merge_resolver::{
    contains_conflict_markers, detect_repo_verification, resolve_and_verify_batch,
    VerificationSource,
};
use tsugi_core::probe::probe_repo_state;
use tsugi_core::types::{
    BackendProtocol, EscalationTaskKind, InferenceRoute, PlanSource, TsugiConfig, TsugiError,
};
use tsugi_core::{AgentPlanOutcome, LlamaCliBackend, PlanOutcome, SafetyVault, TsugiEngine};

// ─────────────────────────────────────────────────────────────────────────────
// Shared Black-Box Test Helpers
// ─────────────────────────────────────────────────────────────────────────────

struct CapturedHttpRequest {
    path: String,
    headers_lower: String,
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

            let mut headers_lower = String::new();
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
                headers_lower.push_str(&lower);
            }

            let mut body_bytes = vec![0u8; content_length];
            if content_length > 0 {
                reader
                    .read_exact(&mut body_bytes)
                    .expect("read HTTP body");
            }
            let body: Value = serde_json::from_slice(&body_bytes).unwrap_or(Value::Null);

            captured.push(CapturedHttpRequest {
                path,
                headers_lower,
                body,
            });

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
                let _ = stream.write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n");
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

/// Create a real Cargo workspace repo in `RepositoryState::Merge` with:
/// - `src/lib.rs` (conflicted: signature change vs new helper)
/// - `src/main.rs` (conflicted: banner/version conflict)
/// - `src/caller.rs` (non-conflicted file on `main` calling old 1-arg `compute(10)`)
fn setup_cargo_multi_file_conflict_repo(repo_dir: &Path) {
    init_git_repo(repo_dir);

    write_file(
        &repo_dir.join("Cargo.toml"),
        "[package]\nname = \"merge_demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &repo_dir.join("src/lib.rs"),
        "pub mod caller;\n\npub fn compute(x: i32) -> i32 {\n    x + 1\n}\n",
    );
    write_file(
        &repo_dir.join("src/caller.rs"),
        "use crate::compute;\n\npub fn run_caller() -> i32 {\n    compute(10)\n}\n",
    );
    write_file(
        &repo_dir.join("src/main.rs"),
        "fn main() {\n    let v = merge_demo::caller::run_caller();\n    println!(\"base: {v}\");\n}\n",
    );
    run_git(repo_dir, &["add", "."]);
    run_git(repo_dir, &["commit", "-m", "chore: base crate"]);

    // Feature branch changes compute(x) -> compute(x, y) and updates main.rs
    run_git(repo_dir, &["checkout", "-b", "feature/two-arg"]);
    write_file(
        &repo_dir.join("src/lib.rs"),
        "pub mod caller;\n\npub fn compute(x: i32, y: i32) -> i32 {\n    x + y\n}\n",
    );
    write_file(
        &repo_dir.join("src/main.rs"),
        "fn main() {\n    let v = merge_demo::caller::run_caller();\n    println!(\"feature: {v}\");\n}\n",
    );
    run_git(repo_dir, &["add", "src/lib.rs", "src/main.rs"]);
    run_git(
        repo_dir,
        &["commit", "-m", "feat: add second arg to compute"],
    );

    // Main branch modifies lib.rs (different change) and main.rs, keeping caller.rs calling compute(10)
    run_git(repo_dir, &["checkout", "main"]);
    write_file(
        &repo_dir.join("src/lib.rs"),
        "pub mod caller;\n\npub fn compute(x: i32) -> i32 {\n    x * 2\n}\n",
    );
    write_file(
        &repo_dir.join("src/main.rs"),
        "fn main() {\n    let v = merge_demo::caller::run_caller();\n    println!(\"main: {v}\");\n}\n",
    );
    run_git(repo_dir, &["add", "src/lib.rs", "src/main.rs"]);
    run_git(repo_dir, &["commit", "-m", "fix: double compute on main"]);

    run_git_expect_conflict(repo_dir, &["merge", "feature/two-arg"]);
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

fn anthropic_tool_use_response(id: &str, name: &str, input: Value) -> Value {
    json!({
        "id": "msg_mock",
        "type": "message",
        "role": "assistant",
        "content": [{
            "type": "tool_use",
            "id": id,
            "name": name,
            "input": input
        }]
    })
}

fn gemini_function_call_response(name: &str, args: Value) -> Value {
    json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [{
                    "functionCall": {
                        "name": name,
                        "args": args
                    }
                }]
            }
        }]
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// R1: Hybrid Routing, Legacy Config Compatibility & Local Tier-0 Safety
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn r1_legacy_config_compat_and_debug_redaction() {
    let legacy_json = r#"{
        "primary_model_path": null,
        "fallback_model_path": null,
        "max_context_tokens": 2048,
        "max_generation_tokens": 512,
        "fallback_memory_threshold_bytes": 1200000000,
        "require_confirmation_for_dangerous": true,
        "auto_snapshot": true,
        "grammar_path": null,
        "n_threads": 4,
        "prompt_lookup_decoding": true
    }"#;

    let mut cfg: TsugiConfig =
        serde_json::from_str(legacy_json).expect("legacy config.json should deserialize");
    assert_eq!(cfg.max_context_tokens, 2048);
    assert_eq!(cfg.max_generation_tokens, 512);
    assert_eq!(cfg.max_repair_iterations, 3);
    assert!(cfg.auto_detect_verify_cmd);
    assert!(cfg.escalate_semantic_conflicts);
    assert!(cfg.escalate_multi_file_merges);
    assert!(cfg.escalate_failed_repairs);
    assert!(cfg.escalation_fallback_to_local);
    assert!(cfg.merge_api_base.is_none());
    assert!(cfg.merge_api_key.is_none());

    cfg.merge_api_key = Some("sk-secret-merge-token-9876".to_string());
    let debug_out = format!("{cfg:?}");
    assert!(debug_out.contains("[REDACTED]"));
    assert!(!debug_out.contains("sk-secret-merge-token-9876"));
}

#[test]
fn r1_hybrid_routing_and_tier0_stays_local_without_hitting_merge_api() {
    let tmp = TempDir::new().expect("tempdir");
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
    init_git_repo(&repo_dir);
    write_file(&repo_dir.join("README.md"), "hello\n");
    run_git(&repo_dir, &["add", "README.md"]);
    run_git(&repo_dir, &["commit", "-m", "init"]);
    // Create second commit and detach HEAD so Tier-0 handles bare zero-intent deterministically
    write_file(&repo_dir.join("README.md"), "hello v2\n");
    run_git(&repo_dir, &["add", "README.md"]);
    run_git(&repo_dir, &["commit", "-m", "second"]);
    run_git(&repo_dir, &["checkout", "HEAD~1"]);

    let clean_detached_state = probe_repo_state(&repo_dir).expect("probe clean detached repo");
    assert!(clean_detached_state.conflicts.is_empty());

    let (unused_url, hit_count) = spawn_unused_http_server();

    let cfg = TsugiConfig {
        merge_api_base: Some(unused_url.clone()),
        merge_model: Some("claude-sonnet-4-20250514".to_string()),
        ..Default::default()
    };
    // openai_api_base intentionally None

    // Clean state: simple Git & non-conflicted agent planning stay on Local1_5B
    assert_eq!(
        select_inference_route(
            EscalationTaskKind::SimpleGitOrDiagnose,
            &clean_detached_state,
            &cfg
        ),
        InferenceRoute::Local1_5B
    );
    assert_eq!(
        select_inference_route(
            EscalationTaskKind::AgentPlanning,
            &clean_detached_state,
            &cfg
        ),
        InferenceRoute::Local1_5B
    );

    // Escalated task kinds route to merge_api_base
    for task in [
        EscalationTaskKind::SemanticConflict,
        EscalationTaskKind::MultiFileMerge,
        EscalationTaskKind::FailedVerificationRepair,
    ] {
        match select_inference_route(task, &clean_detached_state, &cfg) {
            InferenceRoute::Escalated(ep) => {
                assert_eq!(ep.base_url, unused_url);
                assert_eq!(ep.model, "claude-sonnet-4-20250514");
                assert!(ep.source_is_merge_config);
            }
            other => panic!("expected Escalated route for {task:?}, got {other:?}"),
        }
    }

    // TsugiEngine::plan and plan_agentic resolve Tier-0 locally with 0 HTTP requests
    let vault = open_isolated_vault(&tmp);
    let engine = TsugiEngine::with_components(cfg, vault, Box::new(LlamaCliBackend));

    let plan_outcome = engine
        .plan(&clean_detached_state, "")
        .expect("plan detached head");
    match plan_outcome {
        PlanOutcome::Ready(plan) => assert_eq!(plan.source, PlanSource::Tier0),
        other => panic!("expected Tier-0 Ready plan, got {other:?}"),
    }

    let agent_outcome = engine
        .plan_agentic(&repo_dir, "", &[])
        .expect("plan_agentic detached head");
    match agent_outcome {
        AgentPlanOutcome::Ready { plan, .. } => assert_eq!(plan.source, PlanSource::Tier0),
        other => panic!("expected Tier-0 AgentPlanOutcome::Ready, got {other:?}"),
    }

    assert_eq!(
        hit_count.load(Ordering::SeqCst),
        0,
        "Tier-0 local operations must never contact merge_api_base"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// R2: Multi-Protocol Native Tool-Calling & Expanded Context (>1200 chars, >6 steps)
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn r2_multi_protocol_native_tool_calling_openai_anthropic_gemini() {
    let tmp = TempDir::new().expect("tempdir");
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
    init_git_repo(&repo_dir);
    write_file(&repo_dir.join("a.txt"), "one\n");
    run_git(&repo_dir, &["add", "a.txt"]);
    run_git(&repo_dir, &["commit", "-m", "init"]);

    let plan_args = json!({
        "root_cause": "Create topic branch cleanly",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [{
            "cmd": "git switch -c feat/topic",
            "explanation": "Create and switch to feat/topic",
            "requires_confirmation": false
        }],
        "rollback_cmd": "git switch main",
        "confidence": 0.95
    });

    struct Case {
        protocol: BackendProtocol,
        model: &'static str,
        api_key: &'static str,
        response: Value,
        expected_path: &'static str,
        expected_header_substr: &'static str,
        expected_schema_key: &'static str,
    }

    let cases = [
        Case {
            protocol: BackendProtocol::OpenAiCompatible,
            model: "gpt-4o",
            api_key: "sk-openai-test",
            response: openai_tool_call_response("call_oai_1", "propose_plan", plan_args.clone()),
            expected_path: "/chat/completions",
            expected_header_substr: "authorization: bearer sk-openai-test",
            expected_schema_key: "tools",
        },
        Case {
            protocol: BackendProtocol::Anthropic,
            model: "claude-sonnet-4-20250514",
            api_key: "sk-ant-test",
            response: anthropic_tool_use_response("toolu_1", "propose_plan", plan_args.clone()),
            expected_path: "/v1/messages",
            expected_header_substr: "x-api-key: sk-ant-test",
            expected_schema_key: "input_schema",
        },
        Case {
            protocol: BackendProtocol::Gemini,
            model: "gemini-2.5-pro",
            api_key: "gem-key-test",
            response: gemini_function_call_response("propose_plan", plan_args),
            expected_path: "/v1beta/models/gemini-2.5-pro:generateContent",
            expected_header_substr: "x-goog-api-key: gem-key-test",
            expected_schema_key: "functionDeclarations",
        },
    ];

    for (idx, case) in cases.iter().enumerate() {
        let (base_url, _hits, handle) = spawn_mock_http_server(vec![case.response.clone()]);

        // Set key via merge_api_key fallback when merge_api_base is None, OR env var
        let env_name = format!("TSUGI_TEST_KEY_{idx}");
        // SAFETY: test runs single-threaded per unique env var name
        unsafe { std::env::set_var(&env_name, case.api_key) };
        let cfg = TsugiConfig {
            openai_api_base: Some(base_url),
            openai_model: Some(case.model.to_string()),
            openai_protocol: Some(case.protocol),
            openai_api_key_env: Some(env_name.clone()),
            ..Default::default()
        };

        let vault = open_isolated_vault(&tmp);
        let engine = TsugiEngine::with_components(cfg, vault, Box::new(LlamaCliBackend));

        let outcome = engine
            .plan_agentic(&repo_dir, "create a branch named feat/topic", &[])
            .expect("plan_agentic escalated protocol");
        match outcome {
            AgentPlanOutcome::Ready { plan, .. } => {
                assert_eq!(plan.execution_steps[0].cmd, "git switch -c feat/topic");
            }
            other => panic!("expected Ready outcome for {:?}, got {other:?}", case.protocol),
        }

        let captured = handle.join().expect("join mock server");
        assert_eq!(captured.len(), 1);
        let req = &captured[0];
        assert_eq!(req.path, case.expected_path);
        assert!(
            req.headers_lower.contains(case.expected_header_substr),
            "missing header `{}` in:\n{}",
            case.expected_header_substr,
            req.headers_lower
        );
        let body_str = req.body.to_string();
        assert!(
            body_str.contains(case.expected_schema_key),
            "expected `{}` in payload: {body_str}",
            case.expected_schema_key
        );
        assert!(
            !body_str.contains("<|im_start|>"),
            "escalated native tool payload must not contain ChatML tags"
        );
    }
}

#[test]
fn r2_escalated_plan_agentic_preserves_long_inspect_and_exceeds_six_steps() {
    let tmp = TempDir::new().expect("tempdir");
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
    init_git_repo(&repo_dir);

    // Create a file whose git show output is > 3,500 chars with a distinct tail marker beyond 1,200 chars
    let mut big_content = String::new();
    for i in 0..80 {
        big_content.push_str(&format!(
            "line_{i:03}_payload_padding_for_expanded_inspect_context_check\n"
        ));
    }
    big_content.push_str("UNIQUE_TAIL_MARKER_PAST_1200_CHARS\n");
    assert!(big_content.len() > 3500);

    write_file(&repo_dir.join("big.txt"), &big_content);
    run_git(&repo_dir, &["add", "big.txt"]);
    run_git(&repo_dir, &["commit", "-m", "add large tracked file"]);

    // 7 inspect steps (> 6) followed by propose_plan on step 8
    let mut responses = Vec::new();
    responses.push(openai_tool_call_response(
        "call_0",
        "git_inspect",
        json!({
            "thought": "Inspect full big.txt",
            "cmds": ["git show HEAD:big.txt"]
        }),
    ));
    for step in 1..7 {
        responses.push(openai_tool_call_response(
            &format!("call_{step}"),
            "git_inspect",
            json!({
                "thought": format!("Additional read-only check {step}"),
                "cmds": ["git log --oneline -n 1"]
            }),
        ));
    }
    responses.push(openai_tool_call_response(
        "call_final",
        "propose_plan",
        json!({
            "root_cause": "Inspected full context and ready to switch branch",
            "risk_tier": "MUTATING_SAFE",
            "execution_steps": [{
                "cmd": "git switch -c feat/after-7-inspects",
                "explanation": "Create branch after 7 inspections",
                "requires_confirmation": false
            }],
            "rollback_cmd": "git switch main",
            "confidence": 0.99
        }),
    ));

    let (base_url, _hits, handle) = spawn_mock_http_server(responses);

    let cfg = TsugiConfig {
        openai_api_base: Some(base_url),
        openai_model: Some("gpt-4o".to_string()),
        escalated_max_agent_steps: 10,
        ..Default::default()
    };

    let vault = open_isolated_vault(&tmp);
    let engine = TsugiEngine::with_components(cfg, vault, Box::new(LlamaCliBackend));

    let outcome = engine
        .plan_agentic(&repo_dir, "inspect big.txt thoroughly then create branch", &[])
        .expect("plan_agentic >6 steps");

    match outcome {
        AgentPlanOutcome::Ready { plan, observations } => {
            assert_eq!(observations.len(), 7, "should run all 7 inspect steps (> 6)");
            assert!(
                observations[0]
                    .output
                    .contains("UNIQUE_TAIL_MARKER_PAST_1200_CHARS"),
                "INSPECT output must not be truncated at 1200 chars"
            );
            assert_eq!(
                plan.execution_steps[0].cmd,
                "git switch -c feat/after-7-inspects"
            );
        }
        other => panic!("expected AgentPlanOutcome::Ready, got {other:?}"),
    }

    let captured = handle.join().expect("join mock server");
    assert_eq!(captured.len(), 8);
    // Step 2 request must contain the non-truncated >1200-char observation and no ChatML tags
    let step2_str = captured[1].body.to_string();
    assert!(step2_str.contains("UNIQUE_TAIL_MARKER_PAST_1200_CHARS"));
    for req in &captured {
        assert!(!req.body.to_string().contains("<|im_start|>"));
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// R3: Auto-Detected Repository Verification
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn r3_detect_repo_verification_all_manifests_and_override() {
    let default_cfg = TsugiConfig::default();

    // 1. Cargo.toml -> cargo check --all-targets
    {
        let tmp = TempDir::new().unwrap();
        write_file(&tmp.path().join("Cargo.toml"), "[package]\nname=\"x\"\n");
        let plan = detect_repo_verification(tmp.path(), &default_cfg).unwrap();
        assert_eq!(plan.source, VerificationSource::CargoToml);
        assert_eq!(plan.command, "cargo check --all-targets");

        // Explicit conflict_verify_cmd overrides auto-detection
        let mut override_cfg = default_cfg.clone();
        override_cfg.conflict_verify_cmd = Some("cargo test --lib".to_string());
        let ov = detect_repo_verification(tmp.path(), &override_cfg).unwrap();
        assert_eq!(ov.source, VerificationSource::ExplicitConfig);
        assert_eq!(ov.command, "cargo test --lib");
    }

    // 2. package.json priority (typecheck > check > build > test), skipping npm default placeholder,
    // plus pnpm / yarn / bun lockfile handling
    {
        let tmp = TempDir::new().unwrap();
        write_file(
            &tmp.path().join("package.json"),
            r#"{"scripts":{"test":"echo \"Error: no test specified\" && exit 1"}}"#,
        );
        assert!(detect_repo_verification(tmp.path(), &default_cfg).is_none());

        write_file(
            &tmp.path().join("package.json"),
            r#"{"scripts":{"test":"vitest run","build":"tsc -b","check":"biome check","typecheck":"tsc --noEmit"}}"#,
        );
        let npm_plan = detect_repo_verification(tmp.path(), &default_cfg).unwrap();
        assert_eq!(npm_plan.source, VerificationSource::PackageJson);
        assert_eq!(npm_plan.command, "npm run typecheck");

        // pnpm lockfile -> pnpm run typecheck
        write_file(&tmp.path().join("pnpm-lock.yaml"), "lockfileVersion: '9.0'\n");
        assert_eq!(
            detect_repo_verification(tmp.path(), &default_cfg)
                .unwrap()
                .command,
            "pnpm run typecheck"
        );
        std::fs::remove_file(tmp.path().join("pnpm-lock.yaml")).unwrap();

        // yarn lockfile + only build & test -> yarn run build
        write_file(
            &tmp.path().join("package.json"),
            r#"{"scripts":{"test":"jest","build":"vite build"}}"#,
        );
        write_file(&tmp.path().join("yarn.lock"), "");
        assert_eq!(
            detect_repo_verification(tmp.path(), &default_cfg)
                .unwrap()
                .command,
            "yarn run build"
        );
        std::fs::remove_file(tmp.path().join("yarn.lock")).unwrap();

        // bun lockfile + only test -> bun run test
        write_file(
            &tmp.path().join("package.json"),
            r#"{"scripts":{"test":"vitest run"}}"#,
        );
        write_file(&tmp.path().join("bun.lockb"), "");
        assert_eq!(
            detect_repo_verification(tmp.path(), &default_cfg)
                .unwrap()
                .command,
            "bun run test"
        );
    }

    // 3. pyproject.toml -> pytest
    {
        let tmp = TempDir::new().unwrap();
        write_file(&tmp.path().join("pyproject.toml"), "[project]\nname=\"pyapp\"\n");
        let plan = detect_repo_verification(tmp.path(), &default_cfg).unwrap();
        assert_eq!(plan.source, VerificationSource::PyprojectToml);
        assert_eq!(plan.command, "pytest");
    }

    // 4. go.mod -> go test ./...
    {
        let tmp = TempDir::new().unwrap();
        write_file(&tmp.path().join("go.mod"), "module example.com/demo\n");
        let plan = detect_repo_verification(tmp.path(), &default_cfg).unwrap();
        assert_eq!(plan.source, VerificationSource::GoMod);
        assert_eq!(plan.command, "go test ./...");
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// R3 + R4: Batch Apply + Bounded Repair Loop Convergence & Atomic SafetyVault Rollback
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn r3_r4_batch_apply_and_bounded_repair_loop_converges_end_to_end() {
    let tmp = TempDir::new().expect("tempdir");
    let repo_dir = tmp.path().join("cargo_repo");
    std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
    setup_cargo_multi_file_conflict_repo(&repo_dir);

    let state = probe_repo_state(&repo_dir).expect("probe conflicted repo");
    assert_eq!(state.conflicts.len(), 2);

    // Mock HTTP responses for:
    // 1. Batch synthesis for src/lib.rs (two-arg signature)
    // 2. Batch synthesis for src/main.rs (merged main)
    // -- Then cargo check --all-targets runs and FAILS on src/caller.rs (E0061: expects 2 args) --
    // 3. Repair iter 1 turn 1: read_repo_file("src/caller.rs")
    // 4. Repair iter 1 turn 2: patch_repo_file("src/caller.rs") -> compute(10, 2)
    // 5. Repair iter 1 turn 3: finish_repair
    let responses = vec![
        openai_tool_call_response(
            "synth_lib",
            "submit_merge_resolution",
            json!({
                "rationale": "Adopt two-arg compute while preserving main logic",
                "resolved_code": "pub mod caller;\n\npub fn compute(x: i32, y: i32) -> i32 {\n    (x * 2) + y\n}\n",
                "confidence": 0.95
            }),
        ),
        openai_tool_call_response(
            "synth_main",
            "submit_merge_resolution",
            json!({
                "rationale": "Combine main and feature banner",
                "resolved_code": "fn main() {\n    let v = merge_demo::caller::run_caller();\n    println!(\"merged: {v}\");\n}\n",
                "confidence": 0.95
            }),
        ),
        openai_tool_call_response(
            "repair_read",
            "read_repo_file",
            json!({ "path": "src/caller.rs" }),
        ),
        openai_tool_call_response(
            "repair_patch",
            "patch_repo_file",
            json!({
                "path": "src/caller.rs",
                "search": "compute(10)",
                "replace": "compute(10, 2)",
                "rationale": "Pass second argument to updated compute signature"
            }),
        ),
        openai_tool_call_response(
            "repair_done",
            "finish_repair",
            json!({ "summary": "Updated caller.rs to match compute(x, y)" }),
        ),
    ];

    let (base_url, _hits, handle) = spawn_mock_http_server(responses);

    let cfg = TsugiConfig {
        merge_api_base: Some(base_url),
        merge_model: Some("qwen2.5-coder:32b".to_string()),
        auto_detect_verify_cmd: true,
        max_repair_iterations: 3,
        ..Default::default()
    };

    let vault = open_isolated_vault(&tmp);
    let result =
        resolve_and_verify_batch(&repo_dir, &state, &state.conflicts, &vault, &cfg)
            .expect("batch merge + repair loop should converge cleanly");

    assert!(!result.rolled_back);
    assert_eq!(
        result.verify_command.as_deref(),
        Some("cargo check --all-targets")
    );
    assert_eq!(result.repair_iterations_used, 1);
    assert!(result.resolved_files.contains(&"src/lib.rs".to_string()));
    assert!(result.resolved_files.contains(&"src/main.rs".to_string()));
    assert_eq!(result.repair_files, vec!["src/caller.rs".to_string()]);

    // Verify all files on disk are marker-free and repository has 0 remaining conflicts
    for rel in ["src/lib.rs", "src/main.rs", "src/caller.rs"] {
        let content = std::fs::read_to_string(repo_dir.join(rel)).unwrap();
        assert!(!contains_conflict_markers(&content), "{rel} has markers");
    }
    let caller_text = std::fs::read_to_string(repo_dir.join("src/caller.rs")).unwrap();
    assert!(caller_text.contains("compute(10, 2)"));

    let repo = git2::Repository::open(&repo_dir).unwrap();
    assert!(!repo.index().unwrap().has_conflicts());

    // Confirm repair turn received compiler stderr mentioning caller.rs
    let captured = handle.join().expect("join mock server");
    assert_eq!(captured.len(), 5);
    let repair_req_body = captured[2].body.to_string();
    assert!(
        repair_req_body.contains("caller.rs") && repair_req_body.contains("E0061"),
        "expected compiler stderr mentioning caller.rs / E0061 in repair prompt: {repair_req_body}"
    );
}

#[test]
fn r4_unrecoverable_failure_triggers_atomic_safety_vault_rollback() {
    let tmp = TempDir::new().expect("tempdir");
    let repo_dir = tmp.path().join("rollback_repo");
    std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
    setup_cargo_multi_file_conflict_repo(&repo_dir);

    let orig_lib = std::fs::read_to_string(repo_dir.join("src/lib.rs")).unwrap();
    let orig_main = std::fs::read_to_string(repo_dir.join("src/main.rs")).unwrap();
    let orig_caller = std::fs::read_to_string(repo_dir.join("src/caller.rs")).unwrap();
    assert!(contains_conflict_markers(&orig_lib));
    assert!(contains_conflict_markers(&orig_main));

    let state = probe_repo_state(&repo_dir).expect("probe conflicted repo");

    // Batch synthesis produces intentionally uncompilable code; repair iter 1 creates an
    // untracked file `src/temp_repair_scratch.rs` and fails; repair iter 2 finishes without fixing.
    let responses = vec![
        openai_tool_call_response(
            "s1",
            "submit_merge_resolution",
            json!({
                "rationale": "Broken synthesis",
                "resolved_code": "pub mod caller;\npub fn compute(x: i32, y: i32) -> UNDEFINED_TYPE { x }\n"
            }),
        ),
        openai_tool_call_response(
            "s2",
            "submit_merge_resolution",
            json!({
                "rationale": "Clean main",
                "resolved_code": "fn main() {}\n"
            }),
        ),
        // Repair iteration 1: create untracked file, then finish_repair
        openai_tool_call_response(
            "r1_write",
            "write_repo_file",
            json!({
                "path": "src/temp_repair_scratch.rs",
                "content": "pub fn scratch() {}\n",
                "rationale": "Attempt helper module"
            }),
        ),
        openai_tool_call_response(
            "r1_done",
            "finish_repair",
            json!({ "summary": "First attempt" }),
        ),
        // Repair iteration 2: finish_repair without fixing -> exhausts max_repair_iterations = 2
        openai_tool_call_response(
            "r2_done",
            "finish_repair",
            json!({ "summary": "Still broken" }),
        ),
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
        .expect_err("unrecoverable verification failure must fail and roll back");
    assert!(
        matches!(err, TsugiError::ExecutionFailed { .. }),
        "expected ExecutionFailed, got {err:?}"
    );
    let _ = handle.join();

    // Atomic SafetyVault rollback invariants:
    // 1. Conflicted working tree files and markers restored verbatim
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("src/lib.rs")).unwrap(),
        orig_lib
    );
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("src/main.rs")).unwrap(),
        orig_main
    );
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("src/caller.rs")).unwrap(),
        orig_caller
    );

    // 2. Newly created untracked repair file is deleted
    assert!(
        !repo_dir.join("src/temp_repair_scratch.rs").exists(),
        "untracked file created during failed repair must be removed on rollback"
    );

    // 3. Merge state (.git/MERGE_HEAD) and unmerged index stages (:1:/:2:/:3:) are intact
    let repo = git2::Repository::open(&repo_dir).unwrap();
    assert_eq!(repo.state(), git2::RepositoryState::Merge);
    assert!(repo.index().unwrap().has_conflicts());

    let post_rollback_state = probe_repo_state(&repo_dir).expect("re-probe after rollback");
    assert_eq!(post_rollback_state.conflicts.len(), 2);
}

// ─────────────────────────────────────────────────────────────────────────────
// R5: Generated Lockfile Handling in Batch Mode
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn r5_generated_lockfile_cleared_without_llm_synthesis() {
    let tmp = TempDir::new().expect("tempdir");
    let repo_dir = tmp.path().join("lock_repo");
    std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
    init_git_repo(&repo_dir);

    write_file(
        &repo_dir.join("Cargo.toml"),
        "[package]\nname = \"lock_demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &repo_dir.join("Cargo.lock"),
        "# base lock\nversion = 3\n[[package]]\nname = \"lock_demo\"\nversion = \"0.1.0\"\n",
    );
    write_file(&repo_dir.join("src/lib.rs"), "pub fn ok() -> i32 { 1 }\n");
    run_git(&repo_dir, &["add", "."]);
    run_git(&repo_dir, &["commit", "-m", "base"]);

    run_git(&repo_dir, &["checkout", "-b", "feat"]);
    write_file(
        &repo_dir.join("Cargo.toml"),
        "[package]\nname = \"lock_demo\"\nversion = \"0.2.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &repo_dir.join("Cargo.lock"),
        "# feat lock\nversion = 3\n[[package]]\nname = \"lock_demo\"\nversion = \"0.2.0\"\n",
    );
    run_git(&repo_dir, &["add", "Cargo.toml", "Cargo.lock"]);
    run_git(&repo_dir, &["commit", "-m", "feat bump"]);

    run_git(&repo_dir, &["checkout", "main"]);
    write_file(
        &repo_dir.join("Cargo.toml"),
        "[package]\nname = \"lock_demo\"\nversion = \"0.1.1\"\nedition = \"2021\"\n",
    );
    write_file(
        &repo_dir.join("Cargo.lock"),
        "# main lock\nversion = 3\n[[package]]\nname = \"lock_demo\"\nversion = \"0.1.1\"\n",
    );
    run_git(&repo_dir, &["add", "Cargo.toml", "Cargo.lock"]);
    run_git(&repo_dir, &["commit", "-m", "main bump"]);

    run_git_expect_conflict(&repo_dir, &["merge", "feat"]);

    let state = probe_repo_state(&repo_dir).expect("probe lock conflict");
    assert_eq!(state.conflicts.len(), 2);

    // Only 1 response needed (for Cargo.toml); Cargo.lock must NOT be sent to the LLM
    let (base_url, hits, handle) = spawn_mock_http_server(vec![openai_tool_call_response(
        "toml_only",
        "submit_merge_resolution",
        json!({
            "rationale": "Take newer version in Cargo.toml",
            "resolved_code": "[package]\nname = \"lock_demo\"\nversion = \"0.2.0\"\nedition = \"2021\"\n"
        }),
    )]);

    let cfg = TsugiConfig {
        merge_api_base: Some(base_url),
        merge_model: Some("gpt-4o".to_string()),
        auto_detect_verify_cmd: true,
        ..Default::default()
    };

    let vault = open_isolated_vault(&tmp);
    let result =
        resolve_and_verify_batch(&repo_dir, &state, &state.conflicts, &vault, &cfg)
            .expect("lockfile + Cargo.toml batch should pass");

    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let _ = handle.join();
    assert_eq!(result.resolved_files, vec!["Cargo.toml".to_string()]);
    assert_eq!(result.lockfiles_handled, vec!["Cargo.lock".to_string()]);
    let lock_text = std::fs::read_to_string(repo_dir.join("Cargo.lock")).unwrap();
    assert!(!contains_conflict_markers(&lock_text));
}
