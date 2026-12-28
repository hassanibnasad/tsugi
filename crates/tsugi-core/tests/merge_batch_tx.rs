//! Core transactional tests for `merge_resolver::run_batch_conflict_transaction`.
//!
//! Moved from `tsugi-cli/src/conflict_ui.rs` so core `SafetyVault` checkpoint count,
//! atomic rollback on verification failure, and clean decline semantics are verified
//! directly through `tsugi-core`'s interface.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::json;
use tempfile::TempDir;

use tsugi_core::merge_resolver::{BatchTransactionOutcome, run_batch_conflict_transaction};
use tsugi_core::types::{
    ConflictType, ExecutionStep, PlanSource, ResolutionPlan, RiskTier, TsugiConfig,
};
use tsugi_core::{SafetyVault, TsugiEngine};

fn spawn_mock_openai_server(
    responses: Vec<serde_json::Value>,
) -> (String, Arc<AtomicBool>, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://127.0.0.1:{}/v1", addr.port());
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);

    let handle = std::thread::spawn(move || {
        for resp_json in responses {
            let mut stream = loop {
                if stop_flag.load(Ordering::Relaxed) {
                    return;
                }
                match listener.accept() {
                    Ok((s, _)) => {
                        let _ = s.set_nonblocking(false);
                        break s;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => return,
                }
            };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let lower = line.to_ascii_lowercase();
                if let Some(val) = lower.strip_prefix("content-length:") {
                    content_length = val.trim().parse().unwrap_or(0);
                }
                if line == "\r\n" || line == "\n" {
                    break;
                }
            }
            if content_length > 0 {
                let mut body = vec![0u8; content_length];
                let _ = reader.read_exact(&mut body);
            }
            let body_str = resp_json.to_string();
            let http_resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_str.len(),
                body_str
            );
            let _ = stream.write_all(http_resp.as_bytes());
            let _ = stream.flush();
        }
    });

    (base_url, stop, handle)
}

fn setup_two_file_merge_conflict(repo_dir: &Path) {
    let repo = git2::Repository::init(repo_dir).unwrap();
    let a_path = repo_dir.join("a.txt");
    let b_path = repo_dir.join("b.txt");
    std::fs::write(&a_path, "base a\n").unwrap();
    std::fs::write(&b_path, "base b\n").unwrap();

    let mut index = repo.index().unwrap();
    index.add_path(Path::new("a.txt")).unwrap();
    index.add_path(Path::new("b.txt")).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    let sig = git2::Signature::now("Test", "test@test.com").unwrap();
    let base_commit = repo
        .commit(Some("HEAD"), &sig, &sig, "Base", &tree, &[])
        .unwrap();
    let base_obj = repo.find_object(base_commit, None).unwrap();
    repo.branch("feature", base_obj.as_commit().unwrap(), false)
        .unwrap();

    std::fs::write(&a_path, "ours a\n").unwrap();
    std::fs::write(&b_path, "ours b\n").unwrap();
    index.add_path(Path::new("a.txt")).unwrap();
    index.add_path(Path::new("b.txt")).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let master_parent = repo.head().unwrap().peel_to_commit().unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "Master", &tree, &[&master_parent])
        .unwrap();

    repo.set_head("refs/heads/feature").unwrap();
    repo.checkout_head(Some(git2::build::CheckoutBuilder::new().force()))
        .unwrap();
    std::fs::write(&a_path, "theirs a\n").unwrap();
    std::fs::write(&b_path, "theirs b\n").unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("a.txt")).unwrap();
    index.add_path(Path::new("b.txt")).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let feat_parent = repo.head().unwrap().peel_to_commit().unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "Feature", &tree, &[&feat_parent])
        .unwrap();

    repo.set_head("refs/heads/master").unwrap();
    repo.checkout_head(Some(git2::build::CheckoutBuilder::new().force()))
        .unwrap();
    let feat_annotated = repo
        .find_annotated_commit(
            repo.resolve_reference_from_short_name("feature")
                .unwrap()
                .target()
                .unwrap(),
        )
        .unwrap();
    repo.merge(&[&feat_annotated], None, None).unwrap();
    assert!(repo.index().unwrap().has_conflicts());
}

fn make_merge_resp(id: &str, rationale: &str, content: &str) -> serde_json::Value {
    json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "tool_calls": [{
                    "id": id,
                    "type": "function",
                    "function": {
                        "name": "submit_merge_resolution",
                        "arguments": json!({
                            "rationale": rationale,
                            "resolved_code": content,
                            "confidence": 0.95
                        }).to_string()
                    }
                }]
            }
        }]
    })
}

fn split_targets(
    state: &tsugi_core::types::RepoState,
) -> (Vec<tsugi_core::types::ConflictEntry>, Vec<tsugi_core::types::ConflictEntry>) {
    let mut trees = Vec::new();
    let mut batch = Vec::new();
    for c in &state.conflicts {
        if matches!(c.conflict_type, ConflictType::DeletedByUs | ConflictType::DeletedByThem)
            && c.primary_hunk.is_none()
        {
            trees.push(c.clone());
        } else {
            batch.push(c.clone());
        }
    }
    (trees, batch)
}

#[test]
fn test_batch_transaction_auto_confirm_single_outer_checkpoint() {
    let tmp = TempDir::new().unwrap();
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    setup_two_file_merge_conflict(&repo_dir);

    let (base_url, stop, handle) = spawn_mock_openai_server(vec![
        make_merge_resp("call_a", "Combined a", "merged a\n"),
        make_merge_resp("call_b", "Combined b", "merged b\n"),
    ]);
    let cfg = TsugiConfig {
        merge_api_base: Some(base_url),
        merge_model: Some("mock-coder-32b".to_string()),
        conflict_verify_cmd: Some("git --version".to_string()),
        escalation_fallback_to_local: false,
        ..Default::default()
    };

    let vault = SafetyVault::open(&tmp.path().join("ledger.sqlite")).unwrap();
    let engine = TsugiEngine::with_components(cfg.clone(), vault, tsugi_core::engine::default_backend());
    let state = engine.probe(&repo_dir).unwrap();
    let (trees, batch) = split_targets(&state);

    let outcome = engine.resolve_conflicts_batch(
        &repo_dir,
        &state,
        &trees,
        &batch,
        true,
        |_| Ok::<usize, tsugi_core::types::TsugiError>(0),
        |_, _| Ok(0),
        |_| Ok(true),
    );
    stop.store(true, Ordering::Relaxed);
    handle.join().unwrap();
    let outcome = outcome.expect("batch transaction should succeed");

    match outcome {
        BatchTransactionOutcome::Applied { result, .. } => {
            assert_eq!(result.resolved_files.len(), 2);
        }
        other => panic!("expected Applied outcome, got {other:?}"),
    }

    let refs_out = Command::new("git")
        .args(["for-each-ref", "--format=%(refname)", "refs/tsugi/snapshots/"])
        .current_dir(&repo_dir)
        .output()
        .unwrap();
    let refs_str = String::from_utf8_lossy(&refs_out.stdout);
    let root_snapshots: Vec<&str> = refs_str
        .lines()
        .map(str::trim)
        .filter(|r| !r.is_empty() && !r.ends_with("_head") && !r.contains("_br_"))
        .collect();
    assert_eq!(
        root_snapshots.len(),
        1,
        "Expected exactly 1 outer SafetyVault checkpoint, got:\n{refs_str}"
    );
}

#[test]
fn test_batch_transaction_rolls_back_atomically_on_verify_failure() {
    let tmp = TempDir::new().unwrap();
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    setup_two_file_merge_conflict(&repo_dir);

    let make_finish_resp = |id: &str| {
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": id,
                        "type": "function",
                        "function": {
                            "name": "finish_repair",
                            "arguments": json!({ "summary": "Done" }).to_string()
                        }
                    }]
                }
            }]
        })
    };

    let (base_url, stop, handle) = spawn_mock_openai_server(vec![
        make_merge_resp("c1", "Merged", "merged a\n"),
        make_merge_resp("c2", "Merged", "merged b\n"),
        make_finish_resp("r1"),
        make_finish_resp("r2"),
    ]);

    let cfg = TsugiConfig {
        merge_api_base: Some(base_url),
        merge_model: Some("mock-coder-32b".to_string()),
        conflict_verify_cmd: Some("git non-existent-verify-subcmd".to_string()),
        max_repair_iterations: 2,
        escalation_fallback_to_local: false,
        ..Default::default()
    };

    let vault = SafetyVault::open(&tmp.path().join("ledger.sqlite")).unwrap();
    let engine = TsugiEngine::with_components(cfg.clone(), vault, tsugi_core::engine::default_backend());
    let state = engine.probe(&repo_dir).unwrap();
    let (trees, batch) = split_targets(&state);

    let res = engine.resolve_conflicts_batch(
        &repo_dir,
        &state,
        &trees,
        &batch,
        true,
        |_| Ok::<usize, tsugi_core::types::TsugiError>(0),
        |_, _| Ok(0),
        |_| Ok(true),
    );
    stop.store(true, Ordering::Relaxed);
    handle.join().unwrap();
    let err = res.expect_err("verification failure should return error after rollback");

    assert!(err.to_string().contains("SafetyVault") || err.to_string().contains("Verification"));
    let repo = git2::Repository::open(&repo_dir).unwrap();
    assert!(repo.index().unwrap().has_conflicts());
    assert!(std::fs::read_to_string(repo_dir.join("a.txt")).unwrap().contains("<<<<<<<"));
    assert!(std::fs::read_to_string(repo_dir.join("b.txt")).unwrap().contains("<<<<<<<"));
}

#[test]
fn test_batch_transaction_decline_and_synth_error_leave_prior_snapshot_active() {
    let tmp = TempDir::new().unwrap();
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    setup_two_file_merge_conflict(&repo_dir);

    let vault = SafetyVault::open(&tmp.path().join("ledger.sqlite")).unwrap();
    let prior_plan = ResolutionPlan {
        root_cause: "Prior user operation".to_string(),
        risk_tier: RiskTier::MutatingSafe,
        execution_steps: vec![ExecutionStep {
            cmd: "git status".to_string(),
            explanation: "Prior step".to_string(),
            requires_confirmation: false,
        }],
        rollback_cmd: "tsugi undo".to_string(),
        source: PlanSource::Tier0,
        confidence: 1.0,
    };
    let prior_snapshot = vault.checkpoint(&repo_dir, &prior_plan).unwrap();

    let (base_url, stop, handle) = spawn_mock_openai_server(vec![
        make_merge_resp("c1", "Merged", "merged a\n"),
        make_merge_resp("c2", "Merged", "merged b\n"),
    ]);
    let cfg = TsugiConfig {
        merge_api_base: Some(base_url),
        merge_model: Some("mock-coder-32b".to_string()),
        escalation_fallback_to_local: false,
        ..Default::default()
    };

    let engine = TsugiEngine::with_components(cfg.clone(), vault, tsugi_core::engine::default_backend());
    let state = engine.probe(&repo_dir).unwrap();
    let (trees, batch) = split_targets(&state);

    let outcome = engine.resolve_conflicts_batch(
        &repo_dir,
        &state,
        &trees,
        &batch,
        false,
        |_| Ok::<usize, tsugi_core::types::TsugiError>(0),
        |_, _| Ok(0),
        |_| Ok(false),
    );
    stop.store(true, Ordering::Relaxed);
    handle.join().unwrap();
    let outcome = outcome.expect("declining batch should succeed");

    assert!(matches!(
        outcome,
        BatchTransactionOutcome::Declined {
            restored_snapshot: false
        }
    ));
    let latest = engine
        .latest_snapshot(&repo_dir)
        .unwrap()
        .expect("prior snapshot must still be active");
    assert_eq!(latest.id, prior_snapshot.id);

    let mut bad_cfg = cfg;
    bad_cfg.merge_api_base = Some("http://127.0.0.1:1/v1".to_string());
    let bad_vault = SafetyVault::open(&tmp.path().join("ledger.sqlite")).unwrap();
    let err = run_batch_conflict_transaction(
        &repo_dir,
        &state,
        &trees,
        &batch,
        &bad_vault,
        &bad_cfg,
        true,
        |_| Ok::<usize, tsugi_core::types::TsugiError>(0),
        |_, _| Ok(0),
        |_| Ok(true),
    )
    .expect_err("unreachable endpoint should fail synthesis");
    assert!(!err.to_string().is_empty());
    let latest_after_err = bad_vault
        .get_latest_snapshot_for_repo(&repo_dir)
        .unwrap()
        .expect("prior snapshot must remain active");
    assert_eq!(latest_after_err.id, prior_snapshot.id);
}
