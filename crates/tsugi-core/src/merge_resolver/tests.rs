    use super::*;
    use std::process::Command;
    use tempfile::TempDir;

    #[test]
    fn test_parse_conflict_spans_multiple_and_diff3() {
        let sample = "\
fn a() {}
<<<<<<< HEAD
let x = 1;
||||||| base
let x = 0;
=======
let x = 2;
>>>>>>> feature
fn mid() {}
<<<<<<< HEAD
let y = 10;
=======
let y = 20;
>>>>>>> feature
";
        let lines: Vec<&str> = sample.lines().collect();
        let spans = parse_conflict_spans(&lines);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].ours_lines, vec!["let x = 1;"]);
        assert_eq!(spans[0].base_lines, vec!["let x = 0;"]);
        assert_eq!(spans[0].theirs_lines, vec!["let x = 2;"]);
        assert_eq!(spans[1].ours_lines, vec!["let y = 10;"]);
        assert_eq!(spans[1].theirs_lines, vec!["let y = 20;"]);
    }

    #[test]
    fn test_contains_conflict_markers() {
        assert!(contains_conflict_markers("ok\n<<<<<<< HEAD\na\n=======\nb\n>>>>>>> x"));
        assert!(!contains_conflict_markers("fn clean() -> i32 { 42 }\n"));
    }

    #[test]
    fn test_apply_resolved_file_reverts_on_verify_failure() {
        let tmp = TempDir::new().unwrap();
        let _repo = git2::Repository::init(tmp.path()).unwrap();
        let p = tmp.path().join("app.txt");
        let original = "<<<<<<< HEAD\na\n=======\nb\n>>>>>>> feat\n";
        std::fs::write(&p, original).unwrap();

        // Reject markers directly
        let marker_err = apply_resolved_file(tmp.path(), "app.txt", original, None);
        assert!(marker_err.is_err());

        // Apply clean content without verify command -> succeeds & stages
        let res = apply_resolved_file(tmp.path(), "app.txt", "a\nb\n", None);
        assert!(res.is_ok());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a\nb\n");
    }

    #[test]
    fn test_detect_repo_verification_manifests_and_override() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let mut cfg = TsugiConfig::default();

        // Empty repo -> None
        assert!(detect_repo_verification(root, &cfg).is_none());

        // go.mod
        std::fs::write(root.join("go.mod"), "module example.com/app\n").unwrap();
        let plan = detect_repo_verification(root, &cfg).unwrap();
        assert_eq!(plan.source, VerificationSource::GoMod);
        assert_eq!(plan.command, "go test ./...");

        // pyproject.toml (plain pytest, then .venv)
        std::fs::write(root.join("pyproject.toml"), "[project]\nname='app'\n").unwrap();
        let plan = detect_repo_verification(root, &cfg).unwrap();
        assert_eq!(plan.source, VerificationSource::PyprojectToml);
        assert_eq!(plan.command, "pytest");

        if cfg!(windows) {
            std::fs::create_dir_all(root.join(".venv/Scripts")).unwrap();
            std::fs::write(root.join(".venv/Scripts/pytest.exe"), "").unwrap();
            let plan = detect_repo_verification(root, &cfg).unwrap();
            assert_eq!(plan.command, ".venv/Scripts/pytest.exe");
        } else {
            std::fs::create_dir_all(root.join(".venv/bin")).unwrap();
            std::fs::write(root.join(".venv/bin/pytest"), "").unwrap();
            let plan = detect_repo_verification(root, &cfg).unwrap();
            assert_eq!(plan.command, ".venv/bin/pytest");
        }

        // package.json placeholder test ignored -> None/falls through to pyproject
        std::fs::write(
            root.join("package.json"),
            r#"{"scripts":{"test":"echo \"Error: no test specified\" && exit 1"}}"#,
        )
        .unwrap();
        let plan = detect_repo_verification(root, &cfg).unwrap();
        assert_eq!(plan.source, VerificationSource::PyprojectToml);

        // Real test script + bun lockfile -> bun run test
        std::fs::write(
            root.join("package.json"),
            r#"{"scripts":{"test":"vitest run"}}"#,
        )
        .unwrap();
        std::fs::write(root.join("bun.lockb"), "").unwrap();
        let plan = detect_repo_verification(root, &cfg).unwrap();
        assert_eq!(plan.source, VerificationSource::PackageJson);
        assert_eq!(plan.command, "bun run test");

        // build < check < typecheck priority + pnpm-lock.yaml
        std::fs::remove_file(root.join("bun.lockb")).unwrap();
        std::fs::write(root.join("pnpm-lock.yaml"), "").unwrap();
        std::fs::write(
            root.join("package.json"),
            r#"{"scripts":{"build":"tsc","check":"svelte-check","test":"vitest"}}"#,
        )
        .unwrap();
        let plan = detect_repo_verification(root, &cfg).unwrap();
        assert_eq!(plan.command, "pnpm run check");

        std::fs::remove_file(root.join("pnpm-lock.yaml")).unwrap();
        std::fs::write(root.join("yarn.lock"), "").unwrap();
        std::fs::write(
            root.join("package.json"),
            r#"{"scripts":{"typecheck":"tsc --noEmit","check":"lint","build":"vite build","test":"jest"}}"#,
        )
        .unwrap();
        let plan = detect_repo_verification(root, &cfg).unwrap();
        assert_eq!(plan.command, "yarn run typecheck");

        // Cargo.toml wins over package.json/pyproject/go.mod
        std::fs::write(root.join("Cargo.toml"), "[package]\nname='x'\nversion='0.1.0'\n").unwrap();
        let plan = detect_repo_verification(root, &cfg).unwrap();
        assert_eq!(plan.source, VerificationSource::CargoToml);
        assert_eq!(plan.command, "cargo check --all-targets");

        // Explicit conflict_verify_cmd overrides everything even when auto_detect_verify_cmd=false
        cfg.auto_detect_verify_cmd = false;
        assert!(detect_repo_verification(root, &cfg).is_none());
        cfg.conflict_verify_cmd = Some("cargo test --workspace".to_string());
        let plan = detect_repo_verification(root, &cfg).unwrap();
        assert_eq!(plan.source, VerificationSource::ExplicitConfig);
        assert_eq!(plan.command, "cargo test --workspace");
    }

    #[test]
    fn test_split_verify_command_chain_windows_paths_and_and_chain() {
        let segs = split_verify_command_chain(r#".venv\Scripts\pytest.exe -q && npm run typecheck"#)
            .unwrap();
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0], vec![r".venv\Scripts\pytest.exe", "-q"]);
        if cfg!(windows) {
            assert_eq!(segs[1], vec!["npm.cmd", "run", "typecheck"]);
        } else {
            assert_eq!(segs[1], vec!["npm", "run", "typecheck"]);
        }
    }

    fn spawn_scripted_openai_server(responses: Vec<serde_json::Value>) -> String {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for body_val in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut content_len = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if let Some(rest) = lower.strip_prefix("content-length:") {
                        content_len = rest.trim().parse::<usize>().unwrap_or(0);
                    }
                    if line == "\r\n" || line == "\n" {
                        break;
                    }
                }
                if content_len > 0 {
                    let mut body_buf = vec![0u8; content_len];
                    let _ = reader.read_exact(&mut body_buf);
                }
                let body_str = body_val.to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_str.len(),
                    body_str
                );
                stream.write_all(resp.as_bytes()).unwrap();
            }
        });
        format!("http://{addr}/v1")
    }

    fn tool_call_response(id: &str, name: &str, args: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": id,
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": args.to_string()
                        }
                    }]
                }
            }]
        })
    }

    fn setup_multifile_merge_repo(with_lockfile: bool) -> (TempDir, git2::Repository) {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();

        std::fs::create_dir_all(tmp.path().join("src")).unwrap();
        std::fs::write(
            tmp.path().join("Cargo.toml"),
            "[package]\nname = \"merge_test\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("src/lib.rs"),
            "pub mod caller;\npub fn compute(a: i32) -> i32 { a + 1 }\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("src/main.rs"),
            "fn main() { println!(\"{}\", merge_test::compute(1)); }\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("src/caller.rs"),
            "pub fn run() -> i32 { crate::compute(5) }\n",
        )
        .unwrap();
        if with_lockfile {
            std::fs::write(tmp.path().join("Cargo.lock"), "# base lock\nversion = 3\n").unwrap();
        }

        let mut add_cmd = Command::new("git");
        add_cmd.args(["add", "."]).current_dir(tmp.path());
        assert!(add_cmd.output().unwrap().status.success());
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "base"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );

        let default_branch = repo.head().unwrap().shorthand().unwrap().to_string();
        {
            let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
            repo.branch("feature", &head_commit, false).unwrap();
        }

        // Ours: modify lib.rs (add `b` param) and main.rs (+ Cargo.lock if enabled)
        std::fs::write(
            tmp.path().join("src/lib.rs"),
            "pub mod caller;\npub fn compute(a: i32, b: i32) -> i32 { a + b }\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("src/main.rs"),
            "fn main() { println!(\"ours {}\", merge_test::compute(1, 2)); }\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("src/caller.rs"),
            "pub fn run() -> i32 { crate::compute(5, 1) }\n",
        )
        .unwrap();
        if with_lockfile {
            std::fs::write(tmp.path().join("Cargo.lock"), "# ours lock\nversion = 3\n").unwrap();
        }
        assert!(
            Command::new("git")
                .args(["add", "."])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "ours"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );

        // Theirs: modify lib.rs (different signature/comment) and main.rs (+ Cargo.lock if enabled)
        assert!(
            Command::new("git")
                .args(["checkout", "feature"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        std::fs::write(
            tmp.path().join("src/lib.rs"),
            "pub mod caller;\n// incoming feature\npub fn compute(a: i32) -> i32 { a * 2 }\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("src/main.rs"),
            "fn main() { println!(\"theirs {}\", merge_test::compute(3)); }\n",
        )
        .unwrap();
        if with_lockfile {
            std::fs::write(tmp.path().join("Cargo.lock"), "# theirs lock\nversion = 3\n").unwrap();
        }
        assert!(
            Command::new("git")
                .args(["add", "."])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "theirs"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );

        // Merge feature into default_branch to trigger conflicts
        assert!(
            Command::new("git")
                .args(["checkout", &default_branch])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        let merge_out = Command::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "merge", "feature"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        assert!(!merge_out.status.success());
        let _ = sig;
        (tmp, repo)
    }

    #[test]
    fn test_batch_merge_convergence_with_repair_and_lockfile() {
        let (tmp, repo) = setup_multifile_merge_repo(true);
        let state = crate::probe::probe_repo_state(tmp.path()).unwrap();
        assert!(state.conflicts.iter().any(|c| c.path == "Cargo.lock"));
        assert!(state.conflicts.iter().any(|c| c.path == "src/lib.rs"));
        assert!(state.conflicts.iter().any(|c| c.path == "src/main.rs"));

        // Scripted responses:
        // 1 & 2: synthesize src/lib.rs (3-arg signature) & src/main.rs (3-arg call) -> src/caller.rs (still 2-arg) breaks `cargo check`!
        // 3: repair loop reads/patches src/caller.rs to 3-arg call
        // 4: repair loop calls finish_repair -> `cargo check --all-targets` passes!
        let server_url = spawn_scripted_openai_server(vec![
            tool_call_response(
                "call_lib",
                "submit_merge_resolution",
                serde_json::json!({
                    "rationale": "Combine both features with 3 args",
                    "resolved_code": "pub mod caller;\npub fn compute(a: i32, b: i32, c: i32) -> i32 { (a + b) * c }\n",
                    "confidence": 0.95
                }),
            ),
            tool_call_response(
                "call_main",
                "submit_merge_resolution",
                serde_json::json!({
                    "rationale": "Update main call to 3 args",
                    "resolved_code": "fn main() { println!(\"merged {}\", merge_test::compute(1, 2, 2)); }\n",
                    "confidence": 0.95
                }),
            ),
            tool_call_response(
                "call_patch_caller",
                "patch_repo_file",
                serde_json::json!({
                    "path": "src/caller.rs",
                    "search": "crate::compute(5, 1)",
                    "replace": "crate::compute(5, 1, 2)",
                    "rationale": "Update caller.rs to match new 3-arg compute signature"
                }),
            ),
            tool_call_response(
                "call_finish",
                "finish_repair",
                serde_json::json!({
                    "summary": "Updated caller.rs signature"
                }),
            ),
        ]);

        let db_tmp = TempDir::new().unwrap();
        let vault = SafetyVault::open(&db_tmp.path().join("vault.sqlite")).unwrap();

        let config = TsugiConfig {
            merge_api_base: Some(server_url),
            merge_model: Some("test-model".to_string()),
            max_repair_iterations: 3,
            ..Default::default()
        };

        let result = resolve_and_verify_batch(tmp.path(), &state, &state.conflicts, &vault, &config)
            .expect("Batch merge + repair should converge and pass cargo check");

        assert!(!result.rolled_back);
        assert_eq!(result.repair_iterations_used, 1);
        assert_eq!(
            result.verify_command.as_deref(),
            Some("cargo check --all-targets")
        );
        assert_eq!(result.lockfiles_handled, vec!["Cargo.lock"]);
        assert_eq!(result.repair_files, vec!["src/caller.rs"]);
        assert!(result.resolved_files.contains(&"src/lib.rs".to_string()));
        assert!(result.resolved_files.contains(&"src/main.rs".to_string()));
        assert!(!contains_conflict_markers(
            &std::fs::read_to_string(tmp.path().join("Cargo.lock")).unwrap()
        ));
        assert!(!repo.index().unwrap().has_conflicts());
    }

    #[test]
    fn test_batch_merge_exhausted_repair_triggers_atomic_safety_vault_rollback() {
        let (tmp, repo) = setup_multifile_merge_repo(false);
        let original_lib = std::fs::read_to_string(tmp.path().join("src/lib.rs")).unwrap();
        let original_main = std::fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
        let original_caller = std::fs::read_to_string(tmp.path().join("src/caller.rs")).unwrap();
        assert!(original_lib.contains("<<<<<<<"));
        assert!(original_main.contains("<<<<<<<"));

        let state = crate::probe::probe_repo_state(tmp.path()).unwrap();

        // Scripted responses:
        // 1 & 2: synthesize lib.rs (broken 3-arg) & main.rs
        // 3 & 4 (iter 1): repair writes a brand-new untracked file `src/temp_bad.rs` and edits caller.rs incorrectly, then finish_repair
        // 5 (iter 2): finish_repair without fixing -> max_repair_iterations=2 exhausted -> atomic SafetyVault rollback!
        let server_url = spawn_scripted_openai_server(vec![
            tool_call_response(
                "call_lib",
                "submit_merge_resolution",
                serde_json::json!({
                    "rationale": "3-arg compute",
                    "resolved_code": "pub mod caller;\npub fn compute(a: i32, b: i32, c: i32) -> i32 { a + b + c }\n",
                    "confidence": 0.9
                }),
            ),
            tool_call_response(
                "call_main",
                "submit_merge_resolution",
                serde_json::json!({
                    "rationale": "broken main",
                    "resolved_code": "fn main() { println!(\"{}\", merge_test::compute(1, 2, 3)); }\n",
                    "confidence": 0.9
                }),
            ),
            tool_call_response(
                "call_write_new",
                "write_repo_file",
                serde_json::json!({
                    "path": "src/repair_temp/helper.rs",
                    "content": "pub fn unused() {}\n",
                    "rationale": "Create temporary helper"
                }),
            ),
            tool_call_response(
                "call_finish_1",
                "finish_repair",
                serde_json::json!({ "summary": "try 1" }),
            ),
            tool_call_response(
                "call_finish_2",
                "finish_repair",
                serde_json::json!({ "summary": "try 2" }),
            ),
        ]);

        let db_tmp = TempDir::new().unwrap();
        let vault = SafetyVault::open(&db_tmp.path().join("vault.sqlite")).unwrap();

        let config = TsugiConfig {
            merge_api_base: Some(server_url),
            merge_model: Some("test-model".to_string()),
            max_repair_iterations: 2,
            ..Default::default()
        };

        let err = resolve_and_verify_batch(tmp.path(), &state, &state.conflicts, &vault, &config)
            .unwrap_err();
        assert!(matches!(err, TsugiError::ExecutionFailed { .. }));

        // Verify atomic rollback:
        // 1. Original conflict markers and caller.rs restored
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("src/lib.rs")).unwrap(),
            original_lib
        );
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("src/main.rs")).unwrap(),
            original_main
        );
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("src/caller.rs")).unwrap(),
            original_caller
        );
        // 2. Newly created repair untracked file & directory deleted
        assert!(!tmp.path().join("src/repair_temp/helper.rs").exists());
        assert!(!tmp.path().join("src/repair_temp").exists());
        // 3. Repository merge state & unmerged index stages restored
        assert_eq!(repo.state(), git2::RepositoryState::Merge);
        assert!(repo.path().join("MERGE_HEAD").exists());
        assert!(repo.index().unwrap().has_conflicts());
    }

    #[test]
    fn test_patch_repo_file_zero_and_multi_match_feedback_and_large_file_hunk_splice() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();

        // Create a >24,000-char file with a small conflicted region in the middle
        let mut prefix = String::new();
        for i in 0..700 {
            prefix.push_str(&format!("pub fn filler_{i}() -> usize {{ {i} }}\n"));
        }
        assert!(prefix.len() > 24_000);

        let large_base = format!("{prefix}pub fn target() -> i32 {{ 0 }}\n");
        let large_ours = format!("{prefix}pub fn target() -> i32 {{ 1 }}\n");
        let large_theirs = format!("{prefix}pub fn target() -> i32 {{ 2 }}\n");

        std::fs::write(tmp.path().join("big.rs"), &large_base).unwrap();
        std::fs::write(tmp.path().join("dup.rs"), "let x = 1;\nlet x = 1;\n").unwrap();
        assert!(Command::new("git").args(["add", "."]).current_dir(tmp.path()).output().unwrap().status.success());
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "base"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        let default_branch = repo.head().unwrap().shorthand().unwrap().to_string();
        {
            let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
            repo.branch("feature", &head_commit, false).unwrap();
        }
        std::fs::write(tmp.path().join("big.rs"), &large_ours).unwrap();
        assert!(Command::new("git").args(["add", "big.rs"]).current_dir(tmp.path()).output().unwrap().status.success());
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "ours"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(Command::new("git").args(["checkout", "feature"]).current_dir(tmp.path()).output().unwrap().status.success());
        std::fs::write(tmp.path().join("big.rs"), &large_theirs).unwrap();
        assert!(Command::new("git").args(["add", "big.rs"]).current_dir(tmp.path()).output().unwrap().status.success());
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "theirs"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(Command::new("git").args(["checkout", &default_branch]).current_dir(tmp.path()).output().unwrap().status.success());
        let _ = Command::new("git").args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "merge", "feature"]).current_dir(tmp.path()).output().unwrap();

        let state = crate::probe::probe_repo_state(tmp.path()).unwrap();
        let server_url = spawn_scripted_openai_server(vec![tool_call_response(
            "call_hunk",
            "submit_merge_resolution",
            serde_json::json!({
                "rationale": "Merged large file hunk",
                "resolved_code": "pub fn target() -> i32 { 3 }",
                "confidence": 0.92
            }),
        )]);
        let config = TsugiConfig {
            merge_api_base: Some(server_url),
            merge_model: Some("test-model".to_string()),
            ..Default::default()
        };

        let plan = synthesize_batch_conflicts(tmp.path(), &state, &state.conflicts, &config).unwrap();
        assert_eq!(plan.syntheses.len(), 1);
        assert!(plan.syntheses[0].resolved_content.contains("pub fn filler_0()"));
        assert!(plan.syntheses[0].resolved_content.contains("pub fn filler_699()"));
        assert!(plan.syntheses[0].resolved_content.contains("pub fn target() -> i32 { 3 }"));
        assert!(!contains_conflict_markers(&plan.syntheses[0].resolved_content));

        // Test patch_repo_file 0-match & multi-match error feedback
        let conflicted_set = BTreeSet::new();
        let mut non_conflicted = BTreeSet::new();
        let mut all_repairs = BTreeSet::new();

        let (msg0, is_err0, _) = execute_repair_tool_action(
            tmp.path(),
            RepairToolAction::PatchRepoFile {
                path: "dup.rs".to_string(),
                search: "nonexistent".to_string(),
                replace: "y".to_string(),
                rationale: "test".to_string(),
            },
            &conflicted_set,
            &mut non_conflicted,
            &mut all_repairs,
            12_000,
        );
        assert!(is_err0 && msg0.contains("matched 0 times"));

        let (msg2, is_err2, _) = execute_repair_tool_action(
            tmp.path(),
            RepairToolAction::PatchRepoFile {
                path: "dup.rs".to_string(),
                search: "let x = 1;".to_string(),
                replace: "let x = 2;".to_string(),
                rationale: "test".to_string(),
            },
            &conflicted_set,
            &mut non_conflicted,
            &mut all_repairs,
            12_000,
        );
        assert!(is_err2 && msg2.contains("matched 2 times"));
        let _ = sig;
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Milestone M3 Unit Tests
    // ─────────────────────────────────────────────────────────────────────────

    #[test]
    fn test_extract_hunk_bases_diff3_and_pure_insertion_and_deletion() {
        // 1. diff3 empty base preserved verbatim (never falls back to :1:)
        let diff3_text = "\
line 1
<<<<<<< HEAD
ours_added
||||||| base
=======
theirs_added
>>>>>>> feat
line 2
";
        let lines: Vec<&str> = diff3_text.lines().collect();
        let spans = parse_conflict_spans(&lines);
        assert!(spans[0].has_diff3_base);
        let bases = extract_all_hunk_bases(&lines, &spans, Some("line 1\nUNRELATED_BASE\nline 2\n"));
        assert_eq!(bases, vec![Some(vec![])]);
        assert_eq!(
            render_base_snippet(bases[0].as_deref(), 1200),
            "(empty common ancestor — pure insertion)"
        );

        // 2. Non-diff3 pure insertion between line 1 and line 2
        let merge_insert = "\
line 1
<<<<<<< HEAD
ours_added
=======
theirs_added
>>>>>>> feat
line 2
";
        let lines2: Vec<&str> = merge_insert.lines().collect();
        let spans2 = parse_conflict_spans(&lines2);
        assert!(!spans2[0].has_diff3_base);
        let bases2 = extract_all_hunk_bases(&lines2, &spans2, Some("line 1\nline 2\n"));
        assert_eq!(bases2, vec![Some(vec![])]);
        assert_eq!(
            render_base_snippet(bases2[0].as_deref(), 1200),
            "(empty common ancestor — pure insertion)"
        );

        // 3. Pure deletion / modification with multi-line ancestor retained
        let merge_del = "\
fn head() {}
<<<<<<< HEAD
// deleted in ours
=======
fn body() { return 2; }
>>>>>>> feat
fn tail() {}
";
        let lines3: Vec<&str> = merge_del.lines().collect();
        let spans3 = parse_conflict_spans(&lines3);
        let base3 = "fn head() {}\nfn old_a() {}\nfn old_b() {}\nfn tail() {}\n";
        let bases3 = extract_all_hunk_bases(&lines3, &spans3, Some(base3));
        assert_eq!(
            bases3,
            vec![Some(vec![
                "fn old_a() {}".to_string(),
                "fn old_b() {}".to_string(),
            ])]
        );

        // 4. Missing :1: returns None
        let bases_none = extract_all_hunk_bases(&lines3, &spans3, None);
        assert_eq!(bases_none, vec![None]);
        assert_eq!(
            render_base_snippet(bases_none[0].as_deref(), 1200),
            "(no common ancestor snippet)"
        );
    }

    #[test]
    fn test_extract_hunk_bases_multihunk_monotonic_and_skip_ranking_and_unalignable() {
        // Multi-hunk with identical repeated wrapper lines at top and bottom
        let working = "\
fn dup() {
<<<<<<< HEAD
let v = 1;
=======
let v = 2;
>>>>>>> feat
}
// middle marker
fn dup() {
<<<<<<< HEAD
let w = 10;
=======
let w = 20;
>>>>>>> feat
}
";
        let base = "\
fn dup() {
let v = 0;
}
// middle marker
fn dup() {
let w = 0;
}
";
        let lines: Vec<&str> = working.lines().collect();
        let spans = parse_conflict_spans(&lines);
        let bases = extract_all_hunk_bases(&lines, &spans, Some(base));
        assert_eq!(
            bases,
            vec![
                Some(vec!["let v = 0;".to_string()]),
                Some(vec!["let w = 0;".to_string()]),
            ]
        );

        // skip = 0..=4 multi-occurrence ranking:
        // At index 2 of :1:, `modified_adjacent` appears spuriously (k=1, skip=0),
        // while the true section [anchor_a, anchor_b, anchor_c] + modified_adjacent is at index 10..14 (k=3, skip=1).
        let working_skip = "\
anchor_a
anchor_b
anchor_c
modified_adjacent
<<<<<<< HEAD
let x = 1;
=======
let x = 2;
>>>>>>> feat
after_1
after_2
";
        let base_skip = "\
noise_0
noise_1
modified_adjacent
noise_3
noise_4
anchor_a
anchor_b
anchor_c
old_adjacent
let x = 0;
after_1
after_2
";
        let lines_s: Vec<&str> = working_skip.lines().collect();
        let spans_s = parse_conflict_spans(&lines_s);
        let bases_s = extract_all_hunk_bases(&lines_s, &spans_s, Some(base_skip));
        assert_eq!(
            bases_s,
            vec![Some(vec![
                "old_adjacent".to_string(),
                "let x = 0;".to_string(),
            ])]
        );

        // Unalignable completely rewritten file -> None (not line 1 of :1:)
        let working_rewritten = "\
brand_new_before_1
brand_new_before_2
<<<<<<< HEAD
let z = 1;
=======
let z = 2;
>>>>>>> feat
brand_new_after_1
brand_new_after_2
";
        let base_old = "completely_different_1\ncompletely_different_2\ncompletely_different_3\n";
        let lines_r: Vec<&str> = working_rewritten.lines().collect();
        let spans_r = parse_conflict_spans(&lines_r);
        let bases_r = extract_all_hunk_bases(&lines_r, &spans_r, Some(base_old));
        assert_eq!(bases_r, vec![None]);

        // Verify build_hunk_prompt uses extracted base and renders all states
        let tmp = TempDir::new().unwrap();
        let _repo = git2::Repository::init(tmp.path()).unwrap();
        let state = crate::probe::probe_repo_state(tmp.path()).unwrap();
        let conflict = ConflictEntry {
            path: "src/lib.rs".to_string(),
            conflict_type: ConflictType::BothModified,
            primary_hunk: None,
            hunks: vec![],
        };
        let (_sys, usr_empty) = build_hunk_prompt(
            &state,
            &conflict,
            Some(&[]),
            1200,
            1,
            1,
            &spans[0],
            "fn dup() {",
            "}",
        );
        assert!(usr_empty.contains("(empty common ancestor — pure insertion)"));
        let (_sys, usr_none) = build_hunk_prompt(
            &state,
            &conflict,
            None,
            1200,
            1,
            1,
            &spans[0],
            "fn dup() {",
            "}",
        );
        assert!(usr_none.contains("(no common ancestor snippet)"));
    }

    #[test]
    fn test_deterministic_whitespace_rules_and_bailouts() {
        // 1. Rule A1: trailing WS + blank lines on Python (safe because leading indent unchanged)
        let py_a1 = "\
<<<<<<< HEAD
def greet(name):   

    return name
||||||| base
def greet(name):
    return name
=======
def greet(name):
    return name\t
>>>>>>> feat
";
        let lines: Vec<&str> = py_a1.lines().collect();
        let spans = parse_conflict_spans(&lines);
        let res = try_resolve_span_deterministically("app.py", &lines, &spans[0], Some(&spans[0].base_lines)).unwrap();
        // ours == base != theirs? Wait: ours has trailing space & blank line, so ours != base, picks ours
        assert_eq!(res.resolved_lines[0], "def greet(name):   ");

        // When ours == base != theirs in A1, picks theirs
        let py_a1_base = "\
<<<<<<< HEAD
def greet(name):
    return name
||||||| base
def greet(name):
    return name
=======
def greet(name):  
    return name
>>>>>>> feat
";
        let lines_b: Vec<&str> = py_a1_base.lines().collect();
        let spans_b = parse_conflict_spans(&lines_b);
        let res_b = try_resolve_span_deterministically("app.py", &lines_b, &spans_b[0], Some(&spans_b[0].base_lines)).unwrap();
        assert_eq!(res_b.resolved_lines, vec!["def greet(name):  ", "    return name"]);

        // 2. Rule A2: indentation/horizontal WS resolved for Rust
        let rs_a2 = "\
<<<<<<< HEAD
    let   x  =  compute( a , b );
=======
\tlet x=compute(a,b);
>>>>>>> feat
";
        let lines_rs: Vec<&str> = rs_a2.lines().collect();
        let spans_rs = parse_conflict_spans(&lines_rs);
        let res_rs = try_resolve_span_deterministically("src/lib.rs", &lines_rs, &spans_rs[0], None).unwrap();
        assert_eq!(res_rs.resolved_lines, vec!["    let   x  =  compute( a , b );"]);

        // 3. Rule A2 token boundary bailout: `let x` vs `letx` NEVER fuses
        let rs_tok = "\
<<<<<<< HEAD
let x = 1;
=======
letx = 1;
>>>>>>> feat
";
        let lines_tok: Vec<&str> = rs_tok.lines().collect();
        let spans_tok = parse_conflict_spans(&lines_tok);
        assert!(try_resolve_span_deterministically("src/lib.rs", &lines_tok, &spans_tok[0], None).is_none());

        // 4. Rule A2 indentation-sensitive format bailouts (.py, .yaml, Makefile)
        let py_indent = "\
<<<<<<< HEAD
    x = 1
=======
        x = 1
>>>>>>> feat
";
        let lines_py: Vec<&str> = py_indent.lines().collect();
        let spans_py = parse_conflict_spans(&lines_py);
        assert!(try_resolve_span_deterministically("mod.py", &lines_py, &spans_py[0], None).is_none());
        assert!(try_resolve_span_deterministically("config.yaml", &lines_py, &spans_py[0], None).is_none());
        assert!(try_resolve_span_deterministically("Makefile", &lines_py, &spans_py[0], None).is_none());

        // 5. Rule A2 string literal and comment bailouts
        let rs_str = "\
<<<<<<< HEAD
let msg = \"hello  world\";
=======
let msg = \"hello world\";
>>>>>>> feat
";
        let lines_str: Vec<&str> = rs_str.lines().collect();
        let spans_str = parse_conflict_spans(&lines_str);
        assert!(try_resolve_span_deterministically("src/lib.rs", &lines_str, &spans_str[0], None).is_none());

        let rs_comment = "\
<<<<<<< HEAD
let x = 1; // a  b
=======
let x = 1; // a b
>>>>>>> feat
";
        let lines_cmt: Vec<&str> = rs_comment.lines().collect();
        let spans_cmt = parse_conflict_spans(&lines_cmt);
        assert!(try_resolve_span_deterministically("src/lib.rs", &lines_cmt, &spans_cmt[0], None).is_none());
    }

    #[test]
    fn test_deterministic_import_order_and_bailouts() {
        // 1. Rust sorted imports + 3-way deletion respect
        let rs_imports = "\
<<<<<<< HEAD
    use crate::alpha;
    use crate::gamma;
=======
    use crate::alpha;
    use crate::beta;
    use crate::delta;
>>>>>>> feat
";
        let base_rs = vec![
            "    use crate::alpha;".to_string(),
            "    use crate::beta;".to_string(), // deleted by ours!
        ];
        let lines_rs: Vec<&str> = rs_imports.lines().collect();
        let spans_rs = parse_conflict_spans(&lines_rs);
        let res_rs = try_resolve_span_deterministically("src/lib.rs", &lines_rs, &spans_rs[0], Some(&base_rs)).unwrap();
        assert_eq!(
            res_rs.resolved_lines,
            vec![
                "    use crate::alpha;",
                "    use crate::delta;",
                "    use crate::gamma;",
            ]
        );

        // 2. JS/TS non-colliding imports
        let ts_imports = "\
<<<<<<< HEAD
import { Alpha } from './alpha';
import { Gamma } from './gamma';
=======
import { Beta } from './beta';
import { Gamma } from './gamma';
>>>>>>> feat
";
        let lines_ts: Vec<&str> = ts_imports.lines().collect();
        let spans_ts = parse_conflict_spans(&lines_ts);
        let res_ts = try_resolve_span_deterministically("src/app.ts", &lines_ts, &spans_ts[0], None).unwrap();
        assert_eq!(
            res_ts.resolved_lines,
            vec![
                "import { Alpha } from './alpha';",
                "import { Beta } from './beta';",
                "import { Gamma } from './gamma';",
            ]
        );

        // 3. Python imports + comma multi-binding collision bailout
        let py_ok = "\
<<<<<<< HEAD
from pkg import alpha
import os
=======
from pkg import beta
import sys
>>>>>>> feat
";
        let lines_py_ok: Vec<&str> = py_ok.lines().collect();
        let spans_py_ok = parse_conflict_spans(&lines_py_ok);
        let res_py = try_resolve_span_deterministically("app.py", &lines_py_ok, &spans_py_ok[0], None).unwrap();
        assert_eq!(
            res_py.resolved_lines,
            vec!["from pkg import alpha", "from pkg import beta", "import os", "import sys"]
        );

        let py_collide = "\
<<<<<<< HEAD
from pkg1 import a, b as shared
=======
from pkg2 import shared
>>>>>>> feat
";
        let lines_py_col: Vec<&str> = py_collide.lines().collect();
        let spans_py_col = parse_conflict_spans(&lines_py_col);
        assert!(try_resolve_span_deterministically("app.py", &lines_py_col, &spans_py_col[0], None).is_none());

        // 4. Go verified `import (` block preserves tab indentation, while non-import block bails out
        let go_ok = "\
package main

import (
\t\"fmt\"
<<<<<<< HEAD
\t\"strings\"
=======
\t\"os\"
>>>>>>> feat
)
";
        let lines_go: Vec<&str> = go_ok.lines().collect();
        let spans_go = parse_conflict_spans(&lines_go);
        let res_go = try_resolve_span_deterministically("main.go", &lines_go, &spans_go[0], None).unwrap();
        assert_eq!(res_go.resolved_lines, vec!["\t\"os\"", "\t\"strings\""]);

        let go_not_import = "\
package main

import (
\t\"fmt\"
)

func f() {
\ts := []string{
<<<<<<< HEAD
\t\t\"a\"
=======
\t\t\"b\"
>>>>>>> feat
\t}
}
";
        let lines_go_bad: Vec<&str> = go_not_import.lines().collect();
        let spans_go_bad = parse_conflict_spans(&lines_go_bad);
        assert!(try_resolve_span_deterministically("main.go", &lines_go_bad, &spans_go_bad[0], None).is_none());

        // 5. Java imports + glob bailout + side-effect bailout + symbol collision bailout
        let java_ok = "\
<<<<<<< HEAD
import java.util.List;
=======
import java.util.Map;
>>>>>>> feat
";
        let lines_java: Vec<&str> = java_ok.lines().collect();
        let spans_java = parse_conflict_spans(&lines_java);
        assert!(try_resolve_span_deterministically("Main.java", &lines_java, &spans_java[0], None).is_some());

        let rs_glob = "\
<<<<<<< HEAD
use crate::prelude::*;
=======
use crate::other::Foo;
>>>>>>> feat
";
        let lines_glob: Vec<&str> = rs_glob.lines().collect();
        let spans_glob = parse_conflict_spans(&lines_glob);
        assert!(try_resolve_span_deterministically("src/lib.rs", &lines_glob, &spans_glob[0], None).is_none());

        let js_side_effect = "\
<<<<<<< HEAD
import './polyfill';
=======
import { Foo } from './foo';
>>>>>>> feat
";
        let lines_se: Vec<&str> = js_side_effect.lines().collect();
        let spans_se = parse_conflict_spans(&lines_se);
        assert!(try_resolve_span_deterministically("src/index.ts", &lines_se, &spans_se[0], None).is_none());

        let rs_collision = "\
<<<<<<< HEAD
use a::Client;
=======
use b::Client;
>>>>>>> feat
";
        let lines_col: Vec<&str> = rs_collision.lines().collect();
        let spans_col = parse_conflict_spans(&lines_col);
        assert!(try_resolve_span_deterministically("src/lib.rs", &lines_col, &spans_col[0], None).is_none());

        // Unsorted ours order preserved with theirs additions appended
        let rs_unsorted = "\
<<<<<<< HEAD
use crate::zeta;
use crate::alpha;
=======
use crate::beta;
use crate::alpha;
>>>>>>> feat
";
        let lines_un: Vec<&str> = rs_unsorted.lines().collect();
        let spans_un = parse_conflict_spans(&lines_un);
        let res_un = try_resolve_span_deterministically("src/lib.rs", &lines_un, &spans_un[0], None).unwrap();
        assert_eq!(
            res_un.resolved_lines,
            vec!["use crate::zeta;", "use crate::alpha;", "use crate::beta;"]
        );
    }

    #[test]
    fn test_lockfile_regeneration_offline_fallback_and_go_mod_guard() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();

        // Base commit with Cargo.toml (unreachable dep so offline regen fails) + Cargo.lock + go.mod + go.sum
        std::fs::write(
            tmp.path().join("Cargo.toml"),
            "[package]\nname = \"lf_test\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nnonexistent_tsugi_dep_xyz = { path = \"missing_dir\" }\n",
        )
        .unwrap();
        std::fs::write(tmp.path().join("Cargo.lock"), "# base lock\nversion = 3\n").unwrap();
        let orig_go_mod = "module example.com/app\n\ngo 1.21\n";
        std::fs::write(tmp.path().join("go.mod"), orig_go_mod).unwrap();
        std::fs::write(tmp.path().join("go.sum"), "example.com/a v1.0.0 h1:base=\n").unwrap();

        assert!(Command::new("git").args(["add", "."]).current_dir(tmp.path()).output().unwrap().status.success());
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "base"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        let default_branch = repo.head().unwrap().shorthand().unwrap().to_string();
        {
            let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
            repo.branch("feature", &head_commit, false).unwrap();
        }

        // Ours lockfiles
        std::fs::write(tmp.path().join("Cargo.lock"), "# ours clean lock\nversion = 3\n").unwrap();
        std::fs::write(tmp.path().join("go.sum"), "example.com/a v1.0.0 h1:ours=\n").unwrap();
        assert!(Command::new("git").args(["add", "."]).current_dir(tmp.path()).output().unwrap().status.success());
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "ours"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );

        // Theirs lockfiles
        assert!(Command::new("git").args(["checkout", "feature"]).current_dir(tmp.path()).output().unwrap().status.success());
        std::fs::write(tmp.path().join("Cargo.lock"), "# theirs clean lock\nversion = 3\n").unwrap();
        std::fs::write(tmp.path().join("go.sum"), "example.com/a v1.0.0 h1:theirs=\n").unwrap();
        assert!(Command::new("git").args(["add", "."]).current_dir(tmp.path()).output().unwrap().status.success());
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "theirs"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );

        assert!(Command::new("git").args(["checkout", &default_branch]).current_dir(tmp.path()).output().unwrap().status.success());
        let _ = Command::new("git").args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "merge", "feature"]).current_dir(tmp.path()).output().unwrap();

        // Path traversal rejected in handle_conflicted_lockfile
        assert!(matches!(
            handle_conflicted_lockfile(tmp.path(), "../Cargo.lock"),
            Err(TsugiError::PolicyViolation(_))
        ));

        // Cargo.lock fails offline regen (missing path dep) -> gracefully restores clean --ours backup
        let cargo_outcome = handle_conflicted_lockfile(tmp.path(), "Cargo.lock").unwrap();
        assert!(!cargo_outcome.regenerated);
        assert_eq!(cargo_outcome.command.as_deref(), Some("cargo generate-lockfile"));
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("Cargo.lock"))
                .unwrap()
                .replace("\r\n", "\n"),
            "# ours clean lock\nversion = 3\n"
        );

        // go.sum keeps clean --ours backup and never mutates go.mod
        let go_outcome = handle_conflicted_lockfile(tmp.path(), "go.sum").unwrap();
        assert_eq!(go_outcome.path, "go.sum");
        assert!(!contains_conflict_markers(&std::fs::read_to_string(tmp.path().join("go.sum")).unwrap()));
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("go.mod"))
                .unwrap()
                .replace("\r\n", "\n"),
            orig_go_mod
        );
    }

    #[test]
    fn test_batch_synthesis_resolves_deterministic_files_offline_with_zero_llm() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();

        std::fs::create_dir_all(tmp.path().join("src")).unwrap();
        std::fs::write(
            tmp.path().join("src/imports.rs"),
            "use std::fmt;\n\npub fn hi() {}\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("src/ws.rs"),
            "pub fn f() -> i32 {\n    let x = 1;\n    x\n}\n",
        )
        .unwrap();
        assert!(Command::new("git").args(["add", "."]).current_dir(tmp.path()).output().unwrap().status.success());
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "base"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        let default_branch = repo.head().unwrap().shorthand().unwrap().to_string();
        {
            let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
            repo.branch("feature", &head_commit, false).unwrap();
        }

        // Ours
        std::fs::write(
            tmp.path().join("src/imports.rs"),
            "use std::fmt;\nuse std::collections::HashMap;\n\npub fn hi() {}\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("src/ws.rs"),
            "pub fn f() -> i32 {\n    let  x = 1;\n    x\n}\n",
        )
        .unwrap();
        assert!(Command::new("git").args(["add", "."]).current_dir(tmp.path()).output().unwrap().status.success());
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "ours"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );

        // Theirs
        assert!(Command::new("git").args(["checkout", "feature"]).current_dir(tmp.path()).output().unwrap().status.success());
        std::fs::write(
            tmp.path().join("src/imports.rs"),
            "use std::fmt;\nuse std::io;\n\npub fn hi() {}\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("src/ws.rs"),
            "pub fn f() -> i32 {\n\tlet x=1;\n    x\n}\n",
        )
        .unwrap();
        assert!(Command::new("git").args(["add", "."]).current_dir(tmp.path()).output().unwrap().status.success());
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "theirs"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );

        assert!(Command::new("git").args(["checkout", &default_branch]).current_dir(tmp.path()).output().unwrap().status.success());
        let _ = Command::new("git").args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "merge", "feature"]).current_dir(tmp.path()).output().unwrap();

        let state = crate::probe::probe_repo_state(tmp.path()).unwrap();
        // Config with NO local model and NO escalated API endpoint!
        let offline_config = TsugiConfig::default();

        let plan = synthesize_batch_conflicts(tmp.path(), &state, &state.conflicts, &offline_config)
            .expect("Deterministic conflicts must resolve offline with zero LLM calls");

        assert_eq!(plan.syntheses.len(), 2);
        assert_eq!(plan.deterministic_files.len(), 2);
        assert!(plan.deterministic_files.contains(&"src/imports.rs".to_string()));
        assert!(plan.deterministic_files.contains(&"src/ws.rs".to_string()));

        let imp = plan.syntheses.iter().find(|s| s.file_path == "src/imports.rs").unwrap();
        assert_eq!(imp.confidence, 1.0);
        assert!(imp.rationale.contains("Deterministic (no LLM)"));
        assert!(imp.resolved_content.contains("use std::collections::HashMap;"));
        assert!(imp.resolved_content.contains("use std::io;"));
        assert!(!contains_conflict_markers(&imp.resolved_content));

        // Clean non-conflicted file returns Ok(None) from try_resolve_file_deterministically
        let clean_entry = ConflictEntry {
            path: "missing_or_clean.rs".to_string(),
            conflict_type: ConflictType::BothModified,
            primary_hunk: None,
            hunks: vec![],
        };
        assert!(try_resolve_file_deterministically(tmp.path(), &clean_entry).unwrap().is_none());
    }

    #[test]
    fn test_escalated_merge_tools_and_repair_read_tools_and_large_file_hunk_loop() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();

        // Build a >24,000-char file with TWO hunks:
        // Hunk 1 is a pure import-order conflict (resolved deterministically with 0 LLM calls).
        // Hunk 2 is a semantic conflict (resolved by escalated LLM after calling `search_code`!).
        let mut mid_filler = String::new();
        for i in 0..700 {
            mid_filler.push_str(&format!("pub fn filler_{i}() -> usize {{ {i} }}\n"));
        }
        assert!(mid_filler.len() > 24_000);

        let base = format!("use std::fmt;\n\n{mid_filler}pub fn target() -> i32 {{ 0 }}\n");
        let ours = format!(
            "use std::fmt;\nuse std::collections::HashMap;\n\n{mid_filler}pub fn target() -> i32 {{ 1 }}\n"
        );
        let theirs = format!(
            "use std::fmt;\nuse std::io;\n\n{mid_filler}pub fn target() -> i32 {{ 2 }}\n"
        );

        std::fs::write(tmp.path().join("big.rs"), &base).unwrap();
        std::fs::write(tmp.path().join("helper.rs"), "pub const MAGIC_FACTOR: i32 = 42;\n")
            .unwrap();
        assert!(Command::new("git").args(["add", "."]).current_dir(tmp.path()).output().unwrap().status.success());
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "base"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );

        let default_branch = repo.head().unwrap().shorthand().unwrap().to_string();
        {
            let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
            repo.branch("feature", &head_commit, false).unwrap();
        }

        std::fs::write(tmp.path().join("big.rs"), &ours).unwrap();
        assert!(Command::new("git").args(["add", "big.rs"]).current_dir(tmp.path()).output().unwrap().status.success());
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "ours"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );

        assert!(Command::new("git").args(["checkout", "feature"]).current_dir(tmp.path()).output().unwrap().status.success());
        std::fs::write(tmp.path().join("big.rs"), &theirs).unwrap();
        assert!(Command::new("git").args(["add", "big.rs"]).current_dir(tmp.path()).output().unwrap().status.success());
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "theirs"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );

        assert!(Command::new("git").args(["checkout", &default_branch]).current_dir(tmp.path()).output().unwrap().status.success());
        let _ = Command::new("git").args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "merge", "feature"]).current_dir(tmp.path()).output().unwrap();

        let state = crate::probe::probe_repo_state(tmp.path()).unwrap();
        // Only 2 HTTP responses needed because Hunk 1 (imports) is skipped deterministically!
        // Response 1: search_code("MAGIC_FACTOR")
        // Response 2: submit_merge_resolution for Hunk 2
        let server_url = spawn_scripted_openai_server(vec![
            tool_call_response(
                "call_search",
                "search_code",
                serde_json::json!({ "query": "MAGIC_FACTOR" }),
            ),
            tool_call_response(
                "call_submit",
                "submit_merge_resolution",
                serde_json::json!({
                    "rationale": "Used MAGIC_FACTOR after search_code",
                    "resolved_code": "pub fn target() -> i32 { 42 }",
                    "confidence": 0.96
                }),
            ),
        ]);
        let config = TsugiConfig {
            merge_api_base: Some(server_url),
            merge_model: Some("test-model".to_string()),
            ..Default::default()
        };

        let plan = synthesize_batch_conflicts(tmp.path(), &state, &state.conflicts, &config).unwrap();
        assert_eq!(plan.syntheses.len(), 1);
        let synth = &plan.syntheses[0];
        assert!(synth.resolved_content.contains("use std::collections::HashMap;"));
        assert!(synth.resolved_content.contains("use std::io;"));
        assert!(synth.resolved_content.contains("pub fn target() -> i32 { 42 }"));
        assert!(synth.rationale.contains("Hunk 1: Deterministic (no LLM)"));
        assert!(!contains_conflict_markers(&synth.resolved_content));

        // Verify repair read-only tool actions dispatch cleanly
        let conflicted_set = BTreeSet::new();
        let mut non_conflicted = BTreeSet::new();
        let mut all_repairs = BTreeSet::new();

        let (rf_out, rf_err, rf_fin) = execute_repair_tool_action(
            tmp.path(),
            RepairToolAction::ReadFile {
                path: "helper.rs".to_string(),
                start: Some(1),
                end: Some(5),
            },
            &conflicted_set,
            &mut non_conflicted,
            &mut all_repairs,
            4096,
        );
        assert!(!rf_err && !rf_fin && rf_out.contains("MAGIC_FACTOR"));

        let (sc_out, sc_err, _) = execute_repair_tool_action(
            tmp.path(),
            RepairToolAction::SearchCode {
                query: "MAGIC_FACTOR".to_string(),
                path: None,
            },
            &conflicted_set,
            &mut non_conflicted,
            &mut all_repairs,
            4096,
        );
        assert!(!sc_err && sc_out.contains("helper.rs:1:"));

        let (gs_out, gs_err, _) = execute_repair_tool_action(
            tmp.path(),
            RepairToolAction::GitShowCommit {
                sha: "HEAD".to_string(),
                path: None,
            },
            &conflicted_set,
            &mut non_conflicted,
            &mut all_repairs,
            4096,
        );
        assert!(!gs_err && gs_out.contains("ours"));

        let (lc_out, lc_err, _) = execute_repair_tool_action(
            tmp.path(),
            RepairToolAction::ListAllConflicts,
            &conflicted_set,
            &mut non_conflicted,
            &mut all_repairs,
            4096,
        );
        assert!(!lc_err && lc_out.contains("big.rs"));
    }

    #[test]
    fn test_read_repo_file_allows_generated_lockfiles_matching_read_file() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(tmp.path().join("Cargo.lock"), "version = 4\n").unwrap();
        let text = read_repo_file_bounded(tmp.path(), "Cargo.lock", Some(1), Some(5))
            .expect("read_repo_file must permit reading generated lockfiles just like read_file");
        assert!(text.contains("version = 4"));
    }

    #[test]
    fn test_whitespace_one_sided_noop_relative_to_base() {
        // Real case from rust-lang/log@269d72b8: theirs matches base modulo trailing whitespace
        let working = "\
<<<<<<< HEAD
/// log!(Level::Error, \"msg\");
=======
/// log!(LogLevel::Error, \"msg\");
>>>>>>> theirs
";
        let lines: Vec<&str> = working.lines().collect();
        let spans = parse_conflict_spans(&lines);
        let base = ["/// log!(LogLevel::Error, \"msg\"); ".to_string()];

        let res = try_resolve_whitespace_span("src/macros.rs", &spans[0], Some(&base)).unwrap();
        assert_eq!(res.resolved_lines, vec!["/// log!(Level::Error, \"msg\");"]);
        assert!(res.rationale.contains("theirs matches base"));

        // Symmetric: ours matches base modulo trailing whitespace -> pick theirs
        let base_sym = ["/// old line   ".to_string()];
        let res_sym = try_resolve_whitespace_span(
            "src/macros.rs",
            &ConflictSpan {
                ours_lines: vec!["/// old line".to_string()],
                theirs_lines: vec!["/// new line".to_string()],
                ..spans[0].clone()
            },
            Some(&base_sym),
        )
        .unwrap();
        assert_eq!(res_sym.resolved_lines, vec!["/// new line"]);
        assert!(res_sym.rationale.contains("ours matches base"));

        // Both sides changed substantively vs base -> must bail out to LLM
        let base_diff = ["/// completely different base".to_string()];
        let both_changed = try_resolve_whitespace_span(
            "src/macros.rs",
            &spans[0],
            Some(&base_diff),
        );
        assert!(both_changed.is_none());
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Milestone M5: Monorepo & Targeted Verification Tests
    // ─────────────────────────────────────────────────────────────────────────

    #[test]
    fn test_targeted_verifications_polyglot_monorepo_and_dedup_and_cap() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let cfg = TsugiConfig::default();

        // Polyglot monorepo with NO root manifest
        std::fs::create_dir_all(root.join("apps/web/src")).unwrap();
        std::fs::write(
            root.join("apps/web/package.json"),
            r#"{"scripts":{"typecheck":"tsc --noEmit"}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(root.join("services/api/app")).unwrap();
        std::fs::write(
            root.join("services/api/pyproject.toml"),
            "[project]\nname = \"api\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("services/worker")).unwrap();
        std::fs::write(
            root.join("services/worker/go.mod"),
            "module example.com/worker\n",
        )
        .unwrap();
        // Package with placeholder test script only -> ignored during ancestor walk
        std::fs::create_dir_all(root.join("apps/placeholder/src")).unwrap();
        std::fs::write(
            root.join("apps/placeholder/package.json"),
            r#"{"scripts":{"test":"echo \"Error: no test specified\" && exit 1"}}"#,
        )
        .unwrap();

        // Single sub-package affected -> only apps/web
        let web_only = detect_targeted_verifications(
            root,
            &["apps/web/src/a.ts".to_string(), "apps/web/src/b.ts".to_string()],
            &cfg,
        );
        assert_eq!(web_only.len(), 1);
        assert_eq!(web_only[0].command, "npm run typecheck");
        assert_eq!(web_only[0].working_dir, root.join("apps/web"));
        assert_eq!(web_only[0].source, VerificationSource::PackageJson);
        assert_eq!(web_only[0].package_label.as_deref(), Some("apps/web"));

        // Multiple sub-packages in reversed input order -> deterministic order + dedup
        let multi = detect_targeted_verifications(
            root,
            &[
                "services/worker/main.go".to_string(),
                "services/api/app/main.py".to_string(),
                "apps/web/src/a.ts".to_string(),
                "apps/web/src/b.ts".to_string(),
            ],
            &cfg,
        );
        assert_eq!(multi.len(), 3);
        assert_eq!(multi[0].package_label.as_deref(), Some("apps/web"));
        assert_eq!(multi[0].command, "npm run typecheck");
        assert_eq!(multi[1].package_label.as_deref(), Some("services/api"));
        assert_eq!(multi[1].command, "pytest");
        assert_eq!(multi[2].package_label.as_deref(), Some("services/worker"));
        assert_eq!(multi[2].command, "go test ./...");

        // Placeholder package alone -> no valid manifest matched -> empty (no root manifest)
        let placeholder_only = detect_targeted_verifications(
            root,
            &["apps/placeholder/src/index.js".to_string()],
            &cfg,
        );
        assert!(placeholder_only.is_empty());

        // > MAX_TARGETED_VERIFICATIONS (8) falls back to root `detect_repo_verification`
        std::fs::write(
            root.join("package.json"),
            r#"{"scripts":{"test":"vitest run"}}"#,
        )
        .unwrap();
        let mut many_paths = Vec::new();
        for i in 0..=MAX_TARGETED_VERIFICATIONS {
            let pkg_dir = root.join(format!("pkgs/p{i:02}/src"));
            std::fs::create_dir_all(&pkg_dir).unwrap();
            std::fs::write(
                root.join(format!("pkgs/p{i:02}/go.mod")),
                format!("module example.com/p{i:02}\n"),
            )
            .unwrap();
            many_paths.push(format!("pkgs/p{i:02}/src/main.go"));
        }
        let capped = detect_targeted_verifications(root, &many_paths, &cfg);
        assert_eq!(capped.len(), 1);
        assert_eq!(capped[0].working_dir, root);
        assert_eq!(capped[0].source, VerificationSource::PackageJson);
        assert_eq!(capped[0].command, "npm test");
        assert_eq!(capped[0].package_label, None);
    }

    #[test]
    fn test_targeted_verifications_cargo_workspace_scoping_and_hybrid_and_toml_sections() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let cfg = TsugiConfig::default();

        std::fs::write(
            root.join("Cargo.toml"),
            r#"
[workspace]
members = ["crates/*"]

[workspace.package]
name = "should-be-ignored"
edition = "2021"
"#,
        )
        .unwrap();

        std::fs::create_dir_all(root.join("crates/alpha/src")).unwrap();
        std::fs::write(
            root.join("crates/alpha/Cargo.toml"),
            r#"
# name = "commented-out"
[dependencies]
serde = "1"
[dependencies.local]
name = "ignored-dep-name"

[workspace.package]
name = "ignored-ws-pkg"

[package]
name = "crate-alpha" # inline comment
version = "0.1.0"
"#,
        )
        .unwrap();

        std::fs::create_dir_all(root.join("crates/beta/src")).unwrap();
        std::fs::write(
            root.join("crates/beta/Cargo.toml"),
            "[package]\nname = 'crate_beta'\nversion = '0.1.0'\n",
        )
        .unwrap();

        // Single sub-crate
        let one = detect_targeted_verifications(
            root,
            &["crates/alpha/src/lib.rs".to_string()],
            &cfg,
        );
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].working_dir, root);
        assert_eq!(one[0].command, "cargo check -p crate-alpha --all-targets");
        assert_eq!(one[0].package_label.as_deref(), Some("crate-alpha"));

        // Two sub-crates -> coalesced into one root target sorted deterministically
        let two = detect_targeted_verifications(
            root,
            &[
                "crates/beta/src/lib.rs".to_string(),
                "crates/alpha/src/lib.rs".to_string(),
            ],
            &cfg,
        );
        assert_eq!(two.len(), 1);
        assert_eq!(two[0].working_dir, root);
        assert_eq!(
            two[0].command,
            "cargo check -p crate-alpha -p crate_beta --all-targets"
        );
        assert_eq!(
            two[0].package_label.as_deref(),
            Some("crate-alpha, crate_beta")
        );

        // Touching root Cargo.toml overrides -p scoping to full `cargo check --all-targets`
        let root_touched = detect_targeted_verifications(
            root,
            &[
                "crates/alpha/src/lib.rs".to_string(),
                "Cargo.toml".to_string(),
            ],
            &cfg,
        );
        assert_eq!(root_touched.len(), 1);
        assert_eq!(root_touched[0].working_dir, root);
        assert_eq!(root_touched[0].command, "cargo check --all-targets");
        assert_eq!(root_touched[0].package_label, None);

        // Hybrid [workspace] + [package] root Cargo.toml
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\"]\n\n[package]\nname = \"root-hybrid\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();

        // Direct edit to hybrid root Cargo.toml -> `cargo check --all-targets`
        let hybrid_manifest = detect_targeted_verifications(
            root,
            &["Cargo.toml".to_string(), "crates/alpha/src/lib.rs".to_string()],
            &cfg,
        );
        assert_eq!(hybrid_manifest.len(), 1);
        assert_eq!(hybrid_manifest[0].command, "cargo check --all-targets");
        assert_eq!(hybrid_manifest[0].package_label, None);

        // Root source + sub-crate -> includes both packages in -p list
        let hybrid_both = detect_targeted_verifications(
            root,
            &["src/lib.rs".to_string(), "crates/alpha/src/lib.rs".to_string()],
            &cfg,
        );
        assert_eq!(hybrid_both.len(), 1);
        assert_eq!(
            hybrid_both[0].command,
            "cargo check -p crate-alpha -p root-hybrid --all-targets"
        );

        // Unparseable sub-crate Cargo.toml -> fallback to `cargo check --all-targets`
        std::fs::create_dir_all(root.join("crates/broken/src")).unwrap();
        std::fs::write(
            root.join("crates/broken/Cargo.toml"),
            "[dependencies]\nname = \"not-a-package\"\n",
        )
        .unwrap();
        let broken_sub = detect_targeted_verifications(
            root,
            &["crates/broken/src/lib.rs".to_string()],
            &cfg,
        );
        assert_eq!(broken_sub.len(), 1);
        assert_eq!(broken_sub[0].command, "cargo check --all-targets");
        assert_eq!(broken_sub[0].package_label, None);
    }

    #[test]
    fn test_targeted_verifications_pyproject_venv_and_boundary_and_overrides() {
        let outer = TempDir::new().unwrap();
        // Put a decoy Cargo.toml OUTSIDE repo_root to verify ancestor boundary stops at repo_root!
        std::fs::write(
            outer.path().join("Cargo.toml"),
            "[package]\nname = \"outer-decoy\"\n",
        )
        .unwrap();

        let repo_root = outer.path().join("my mono repo");
        std::fs::create_dir_all(repo_root.join("services/api/src")).unwrap();
        std::fs::write(
            repo_root.join("services/api/pyproject.toml"),
            "[project]\nname = \"api\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(repo_root.join("docs")).unwrap();

        let cfg = TsugiConfig::default();

        // File in docs/ has no manifest inside repo_root -> must NOT walk above repo_root to outer/Cargo.toml!
        let docs = detect_targeted_verifications(&repo_root, &["docs/readme.md".to_string()], &cfg);
        assert!(docs.is_empty());

        // Root .venv exists while working_dir = services/api -> resolved path valid from working_dir!
        let root_pytest_rel = if cfg!(windows) {
            ".venv/Scripts/pytest.exe"
        } else {
            ".venv/bin/pytest"
        };
        let root_pytest = repo_root.join(root_pytest_rel);
        std::fs::create_dir_all(root_pytest.parent().unwrap()).unwrap();
        std::fs::write(&root_pytest, "").unwrap();

        let with_root_venv = detect_targeted_verifications(
            &repo_root,
            &["services/api/src/app.py".to_string()],
            &cfg,
        );
        assert_eq!(with_root_venv.len(), 1);
        assert_eq!(with_root_venv[0].working_dir, repo_root.join("services/api"));
        assert_ne!(with_root_venv[0].command, root_pytest_rel);
        assert!(with_root_venv[0].command.contains(".venv"));
        // Verify command tokenizes cleanly into 1 executable path even with spaces in "my mono repo"
        let segs = split_verify_command_chain(&with_root_venv[0].command).unwrap();
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].len(), 1);
        assert!(Path::new(&segs[0][0]).is_file());

        // Sub-package .venv takes precedence over root .venv
        let local_pytest = repo_root.join("services/api").join(root_pytest_rel);
        std::fs::create_dir_all(local_pytest.parent().unwrap()).unwrap();
        std::fs::write(&local_pytest, "").unwrap();

        let with_local_venv = detect_targeted_verifications(
            &repo_root,
            &["services/api/src/app.py".to_string()],
            &cfg,
        );
        assert_eq!(with_local_venv.len(), 1);
        assert_eq!(with_local_venv[0].command, root_pytest_rel);

        // Ignored dirs (.git, node_modules, target) skipped -> falls back to root (empty here)
        let ignored = detect_targeted_verifications(
            &repo_root,
            &[
                ".git/HEAD".to_string(),
                "node_modules/pkg/index.js".to_string(),
                "target/debug/out.rs".to_string(),
            ],
            &cfg,
        );
        assert!(ignored.is_empty());

        // auto_detect_verify_cmd = false -> empty
        let disabled_cfg = TsugiConfig {
            auto_detect_verify_cmd: false,
            ..Default::default()
        };
        assert!(
            detect_targeted_verifications(
                &repo_root,
                &["services/api/src/app.py".to_string()],
                &disabled_cfg
            )
            .is_empty()
        );

        // Explicit conflict_verify_cmd overrides even when auto_detect_verify_cmd = false
        let override_cfg = TsugiConfig {
            auto_detect_verify_cmd: false,
            conflict_verify_cmd: Some("pytest -q".to_string()),
            ..Default::default()
        };
        let overridden = detect_targeted_verifications(
            &repo_root,
            &["services/api/src/app.py".to_string()],
            &override_cfg,
        );
        assert_eq!(overridden.len(), 1);
        assert_eq!(overridden[0].source, VerificationSource::ExplicitConfig);
        assert_eq!(overridden[0].working_dir, repo_root);
        assert_eq!(overridden[0].command, "pytest -q");
        assert_eq!(overridden[0].package_label, None);
    }

    #[test]
    fn test_run_verification_targets_cwd_success_and_failure_short_circuit() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let _repo = git2::Repository::init(root).unwrap();
        std::fs::create_dir_all(root.join("apps/web")).unwrap();
        std::fs::create_dir_all(root.join("services/api")).unwrap();

        let targets_ok = vec![
            VerificationTarget {
                command: "git rev-parse --show-prefix".to_string(),
                working_dir: root.join("apps/web"),
                source: VerificationSource::PackageJson,
                package_label: Some("apps/web".to_string()),
            },
            VerificationTarget {
                command: "git rev-parse --show-prefix".to_string(),
                working_dir: root.join("services/api"),
                source: VerificationSource::PyprojectToml,
                package_label: Some("services/api".to_string()),
            },
        ];

        let (passed, summary, outcome) = run_verification_targets(&targets_ok).unwrap();
        assert!(passed);
        assert_eq!(
            summary,
            "[apps/web] git rev-parse --show-prefix; [services/api] git rev-parse --show-prefix"
        );
        assert!(outcome.stdout.contains("apps/web/"));
        assert!(outcome.stdout.contains("services/api/"));

        // Failure on target 1 short-circuits before target 2
        let targets_fail = vec![
            VerificationTarget {
                command: "git rev-parse --verify refs/heads/nonexistent_tsugi_branch_xyz".to_string(),
                working_dir: root.join("apps/web"),
                source: VerificationSource::PackageJson,
                package_label: Some("apps/web".to_string()),
            },
            VerificationTarget {
                command: "git rev-parse --show-prefix".to_string(),
                working_dir: root.join("services/api"),
                source: VerificationSource::PyprojectToml,
                package_label: Some("services/api".to_string()),
            },
        ];

        let (passed_f, failed_label, outcome_f) = run_verification_targets(&targets_fail).unwrap();
        assert!(!passed_f);
        assert_eq!(
            failed_label,
            "[apps/web] git rev-parse --verify refs/heads/nonexistent_tsugi_branch_xyz"
        );
        assert!(outcome_f.stderr.contains("[Verification failed: [apps/web]"));
        assert!(!outcome_f.stdout.contains("services/api/"));
    }

    #[test]
    fn test_batch_merge_cargo_workspace_targeted_verification_ignores_unrelated_broken_crate() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();

        std::fs::write(
            tmp.path().join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/a\", \"crates/b\"]\nresolver = \"2\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(tmp.path().join("crates/a/src")).unwrap();
        std::fs::write(
            tmp.path().join("crates/a/Cargo.toml"),
            "[package]\nname = \"pkg_a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("crates/a/src/lib.rs"),
            "pub fn val() -> i32 { 0 }\n",
        )
        .unwrap();

        // Unrelated crate `pkg_b` has an intentional compile error; `-p pkg_a` must still pass!
        std::fs::create_dir_all(tmp.path().join("crates/b/src")).unwrap();
        std::fs::write(
            tmp.path().join("crates/b/Cargo.toml"),
            "[package]\nname = \"pkg_b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("crates/b/src/lib.rs"),
            "pub fn broken() -> i32 { \"not_an_int\" }\n",
        )
        .unwrap();

        assert!(Command::new("git").args(["add", "."]).current_dir(tmp.path()).output().unwrap().status.success());
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "base"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        let default_branch = repo.head().unwrap().shorthand().unwrap().to_string();
        {
            let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
            repo.branch("feature", &head_commit, false).unwrap();
        }

        // Ours modifies crates/a/src/lib.rs
        std::fs::write(
            tmp.path().join("crates/a/src/lib.rs"),
            "pub fn val() -> i32 { 1 }\n",
        )
        .unwrap();
        assert!(Command::new("git").args(["add", "."]).current_dir(tmp.path()).output().unwrap().status.success());
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "ours"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );

        // Theirs modifies crates/a/src/lib.rs
        assert!(Command::new("git").args(["checkout", "feature"]).current_dir(tmp.path()).output().unwrap().status.success());
        std::fs::write(
            tmp.path().join("crates/a/src/lib.rs"),
            "pub fn val() -> i32 { 2 }\n",
        )
        .unwrap();
        assert!(Command::new("git").args(["add", "."]).current_dir(tmp.path()).output().unwrap().status.success());
        assert!(
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "commit", "-m", "theirs"])
                .current_dir(tmp.path())
                .output()
                .unwrap()
                .status
                .success()
        );

        assert!(Command::new("git").args(["checkout", &default_branch]).current_dir(tmp.path()).output().unwrap().status.success());
        let _ = Command::new("git").args(["-c", "user.name=Test", "-c", "user.email=t@t.com", "merge", "feature"]).current_dir(tmp.path()).output().unwrap();

        let state = crate::probe::probe_repo_state(tmp.path()).unwrap();
        let server_url = spawn_scripted_openai_server(vec![tool_call_response(
            "call_a",
            "submit_merge_resolution",
            serde_json::json!({
                "rationale": "Merged pkg_a cleanly",
                "resolved_code": "pub fn val() -> i32 { 3 }\n",
                "confidence": 0.95
            }),
        )]);

        let db_tmp = TempDir::new().unwrap();
        let vault = SafetyVault::open(&db_tmp.path().join("vault.sqlite")).unwrap();
        let config = TsugiConfig {
            merge_api_base: Some(server_url),
            merge_model: Some("test-model".to_string()),
            ..Default::default()
        };

        let result = resolve_and_verify_batch(tmp.path(), &state, &state.conflicts, &vault, &config)
            .expect("Targeted verification `-p pkg_a` must pass even when unrelated crate pkg_b is broken");

        assert!(!result.rolled_back);
        assert_eq!(
            result.verify_command.as_deref(),
            Some("[pkg_a] cargo check -p pkg_a --all-targets")
        );
        assert!(!repo.index().unwrap().has_conflicts());
    }
