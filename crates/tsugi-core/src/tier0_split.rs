//! # Tier-0 Fast-Path Commit Splitter
//!
//! Provides deterministic, rule-based partitioning of uncommitted working tree changes
//! into logical commits in <1ms without requiring SLM inference.

use std::path::Path;

use crate::types::{ChangedFile, ProposedCommit, SplitCommitPlan};

/// Attempt to deterministically partition a list of changed files into atomic commits.
/// Returns `Some(SplitCommitPlan)` if the changes can be cleanly segmented, or `None`
/// if the changes are intermingled and require SLM semantic clustering.
pub fn try_partition_changes(files: &[ChangedFile]) -> Option<SplitCommitPlan> {
    if files.is_empty() {
        return None;
    }

    // Single file special-case: deterministic commit message (skip scratch artifacts)
    if files.len() == 1 {
        let f = &files[0];
        if is_scratch_or_temp_file(&f.path) {
            return None;
        }
        let (commit_type, scope, msg) = categorize_single_file(&f.path);
        return Some(SplitCommitPlan {
            summary: format!("Single file change in {}", f.path),
            commits: vec![ProposedCommit {
                commit_type,
                scope,
                message: msg,
                explanation: format!("Isolated modification to {}", f.path),
                files: vec![f.path.clone()],
            }],
            unassigned_files: Vec::new(),
        });
    }

    let (commits, unassigned_files) = build_partition_commits(files, false)?;

    // Partition when we have 2+ distinct commits, or 1 clean commit separated from scratch files
    if commits.len() >= 2 || (!commits.is_empty() && !unassigned_files.is_empty()) {
        Some(SplitCommitPlan {
            summary: format!(
                "Deterministically partitioned into {} atomic commits",
                commits.len()
            ),
            commits,
            unassigned_files,
        })
    } else {
        None
    }
}

/// Deterministically cluster all non-scratch files omitted from an LLM split plan so no
/// source, test, config, or doc file is silently left uncommitted.
pub(crate) fn partition_remainder_files(
    files: &[ChangedFile],
) -> (Vec<ProposedCommit>, Vec<String>) {
    if files.is_empty() {
        return (Vec::new(), Vec::new());
    }
    if files.len() == 1 {
        let f = &files[0];
        if is_scratch_or_temp_file(&f.path) {
            return (Vec::new(), vec![f.path.clone()]);
        }
        let (commit_type, scope, msg) = categorize_single_file(&f.path);
        return (
            vec![ProposedCommit {
                commit_type,
                scope,
                message: msg,
                explanation: format!("Isolated modification to {}", f.path),
                files: vec![f.path.clone()],
            }],
            Vec::new(),
        );
    }

    build_partition_commits(files, true).unwrap_or_default()
}

fn build_partition_commits(
    files: &[ChangedFile],
    allow_other_fallback: bool,
) -> Option<(Vec<ProposedCommit>, Vec<String>)> {
    use std::collections::BTreeMap;

    let mut doc_files = Vec::new();
    let mut dep_files = Vec::new();
    let mut test_files = Vec::new();
    let mut ci_files = Vec::new();
    let mut package_groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut other_dir_groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut root_other_files = Vec::new();
    let mut unassigned_files = Vec::new();

    for f in files {
        let p = f.path.replace('\\', "/");
        if is_scratch_or_temp_file(&p) {
            unassigned_files.push(f.path.clone());
        } else if is_doc_file(&p) {
            doc_files.push(f.path.clone());
        } else if is_dep_or_build_file(&p) {
            dep_files.push(f.path.clone());
        } else if is_test_file(&p) {
            test_files.push(f.path.clone());
        } else if is_ci_or_infra_file(&p) {
            ci_files.push(f.path.clone());
        } else if let Some(pkg) = extract_workspace_package(&p) {
            package_groups.entry(pkg).or_default().push(f.path.clone());
        } else if !allow_other_fallback {
            // Defer ambiguous multi-directory changes to semantic SLM clustering
            return None;
        } else if let Some((top_dir, _)) = p.split_once('/') {
            let scope = top_dir.trim_start_matches('.').to_string();
            if scope.is_empty() {
                root_other_files.push(f.path.clone());
            } else {
                other_dir_groups
                    .entry(scope)
                    .or_default()
                    .push(f.path.clone());
            }
        } else {
            root_other_files.push(f.path.clone());
        }
    }

    let mut commits = Vec::new();

    for (scope, group_files) in package_groups {
        commits.push(ProposedCommit {
            commit_type: "feat".to_string(),
            scope: Some(scope.clone()),
            message: format!("feat({scope}): update {scope} module components"),
            explanation: format!(
                "Changes scoped to {scope} across {} file(s)",
                group_files.len()
            ),
            files: group_files,
        });
    }

    for (scope, group_files) in other_dir_groups {
        commits.push(ProposedCommit {
            commit_type: "feat".to_string(),
            scope: Some(scope.clone()),
            message: format!("feat({scope}): update {scope} files"),
            explanation: format!(
                "Changes under {scope}/ across {} file(s)",
                group_files.len()
            ),
            files: group_files,
        });
    }

    if !ci_files.is_empty() {
        commits.push(ProposedCommit {
            commit_type: "ci".to_string(),
            scope: None,
            message: "ci: update build, container, and pipeline workflows".to_string(),
            explanation: format!(
                "CI/CD and build automation files ({} files)",
                ci_files.len()
            ),
            files: ci_files,
        });
    }

    if !dep_files.is_empty() {
        commits.push(ProposedCommit {
            commit_type: "chore".to_string(),
            scope: Some("deps".to_string()),
            message: "chore(deps): update project dependencies and build configuration".to_string(),
            explanation: format!(
                "Dependency and manifest changes across {} files",
                dep_files.len()
            ),
            files: dep_files,
        });
    }

    if !test_files.is_empty() {
        commits.push(ProposedCommit {
            commit_type: "test".to_string(),
            scope: None,
            message: "test: update test suites and coverage verification".to_string(),
            explanation: format!("Test coverage changes across {} files", test_files.len()),
            files: test_files,
        });
    }

    if !doc_files.is_empty() {
        commits.push(ProposedCommit {
            commit_type: "docs".to_string(),
            scope: None,
            message: "docs: update documentation and specifications".to_string(),
            explanation: format!("Documentation updates across {} files", doc_files.len()),
            files: doc_files,
        });
    }

    if !root_other_files.is_empty() {
        commits.push(ProposedCommit {
            commit_type: "chore".to_string(),
            scope: None,
            message: "chore: update remaining project files".to_string(),
            explanation: format!(
                "Project configuration or top-level updates ({} file(s))",
                root_other_files.len()
            ),
            files: root_other_files,
        });
    }

    Some((commits, unassigned_files))
}

fn extract_workspace_package(p: &str) -> Option<String> {
    let parts: Vec<&str> = p.split('/').collect();
    if parts.len() >= 3
        && matches!(
            parts[0],
            "crates"
                | "packages"
                | "apps"
                | "services"
                | "modules"
                | "libs"
                | "src"
                | "lib"
                | "internal"
                | "pkg"
        )
    {
        let raw = parts[1];
        let scope = raw.strip_prefix("tsugi-").unwrap_or(raw);
        if !scope.is_empty() {
            return Some(scope.to_string());
        }
    }
    if p.starts_with("migrations/") {
        return Some("db".to_string());
    }
    if p.starts_with("scripts/") {
        return Some("scripts".to_string());
    }
    if p.starts_with("training/") {
        return Some("training".to_string());
    }
    if p.starts_with("grammars/") {
        return Some("grammar".to_string());
    }
    None
}

fn categorize_single_file(path_str: &str) -> (String, Option<String>, String) {
    let p = path_str.replace('\\', "/");
    let filename = Path::new(&p)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&p);

    if is_doc_file(&p) {
        ("docs".to_string(), None, format!("docs: update {filename}"))
    } else if is_dep_or_build_file(&p) {
        (
            "chore".to_string(),
            Some("deps".to_string()),
            format!("chore(deps): update {filename}"),
        )
    } else if is_test_file(&p) {
        ("test".to_string(), None, format!("test: update {filename}"))
    } else if let Some(scope) = extract_workspace_package(&p) {
        (
            "feat".to_string(),
            Some(scope.clone()),
            format!("feat({scope}): update {filename}"),
        )
    } else {
        ("feat".to_string(), None, format!("feat: update {filename}"))
    }
}

fn is_doc_file(p: &str) -> bool {
    p.ends_with(".md")
        || p.ends_with(".txt")
        || p.starts_with("docs/")
        || p.contains("/docs/")
        || p.eq_ignore_ascii_case("license")
        || p.eq_ignore_ascii_case("notice")
}

fn is_dep_or_build_file(p: &str) -> bool {
    p.ends_with("Cargo.toml")
        || p.ends_with("Cargo.lock")
        || p.ends_with("package.json")
        || p.ends_with("package-lock.json")
        || p.ends_with("pnpm-lock.yaml")
        || p.ends_with("yarn.lock")
        || p.ends_with("requirements.txt")
        || p.ends_with("pyproject.toml")
        || p.ends_with("go.mod")
        || p.ends_with("go.sum")
}

fn is_ci_or_infra_file(p: &str) -> bool {
    let lower = p.to_lowercase();
    lower.starts_with(".github/workflows/")
        || lower.starts_with(".gitlab-ci")
        || lower == "dockerfile"
        || lower.ends_with("/dockerfile")
        || lower == "docker-compose.yml"
        || lower == "docker-compose.yaml"
        || lower == "makefile"
}

/// Return `true` for scratch, log, or local env artifacts that should default
/// to `unassigned_files` rather than blocking deterministic splits or entering commits.
pub(crate) fn is_scratch_or_temp_file(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    let lower = normalized.to_lowercase();
    let filename = Path::new(&lower)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&lower);

    if filename == ".ds_store" || filename == "thumbs.db" {
        return true;
    }

    if (filename == ".env" || filename.starts_with(".env."))
        && !matches!(filename, ".env.example" | ".env.sample" | ".env.template")
    {
        return true;
    }

    lower.ends_with(".log")
        || lower.ends_with(".tmp")
        || lower.ends_with(".temp")
        || lower.ends_with(".bak")
        || lower.ends_with(".swp")
        || lower.ends_with(".swo")
        || filename.ends_with('~')
}

fn is_test_file(p: &str) -> bool {
    p.starts_with("tests/")
        || p.contains("/tests/")
        || p.ends_with("_test.rs")
        || p.ends_with("test.rs")
        || p.ends_with("_test.py")
        || p.ends_with("test_")
        || p.ends_with(".spec.ts")
        || p.ends_with(".test.ts")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::FileDeltaStatus;

    fn mock_file(path: &str) -> ChangedFile {
        ChangedFile {
            path: path.to_string(),
            status: FileDeltaStatus::Modified,
            additions: 10,
            deletions: 2,
            diff_preview: "+test".to_string(),
        }
    }

    #[test]
    fn test_partition_docs_and_code() {
        let files = vec![
            mock_file("README.md"),
            mock_file("crates/tsugi-core/src/safety_vault.rs"),
        ];

        let plan = try_partition_changes(&files).expect("should partition");
        assert_eq!(plan.commits.len(), 2);
        assert_eq!(plan.commits[0].commit_type, "feat");
        assert_eq!(plan.commits[0].scope.as_deref(), Some("core"));
        assert_eq!(plan.commits[1].commit_type, "docs");
    }

    #[test]
    fn test_partition_multi_subsystem() {
        let files = vec![
            mock_file("Cargo.toml"),
            mock_file("crates/tsugi-core/src/probe.rs"),
            mock_file("crates/tsugi-cli/src/main.rs"),
            mock_file("docs/architecture.md"),
        ];

        let plan = try_partition_changes(&files).expect("should partition");
        assert_eq!(plan.commits.len(), 4);
    }

    #[test]
    fn test_single_file_partition() {
        let files = vec![mock_file("README.md")];
        let plan = try_partition_changes(&files).expect("single file plan");
        assert_eq!(plan.commits.len(), 1);
        assert_eq!(plan.commits[0].commit_type, "docs");
    }

    #[test]
    fn test_ambiguous_files_returns_none() {
        // Files in an unknown directory root
        let files = vec![mock_file("app/index.js"), mock_file("server/main.go")];
        assert!(try_partition_changes(&files).is_none());
    }

    #[test]
    fn test_generic_monorepo_packages_partitioned() {
        let files = vec![
            mock_file("packages/auth/index.ts"),
            mock_file("services/billing/main.go"),
            mock_file("docs/api.md"),
        ];
        let plan =
            try_partition_changes(&files).expect("generic monorepo packages should partition");
        assert_eq!(plan.commits.len(), 3);
    }

    #[test]
    fn test_scratch_and_log_files_left_unassigned() {
        let files = vec![
            mock_file("crates/tsugi-cli/src/setup.rs"),
            mock_file("crates/tsugi-core/src/engine.rs"),
            mock_file("training/publish_hf.py"),
            mock_file("README.md"),
            mock_file("excalidraw.log"),
            mock_file(".env.local"),
        ];
        let plan = try_partition_changes(&files).expect("scratch files should not block Tier-0");
        assert_eq!(plan.commits.len(), 4);
        assert_eq!(plan.unassigned_files, vec!["excalidraw.log", ".env.local"]);
    }

    #[test]
    fn test_env_example_is_not_treated_as_scratch() {
        assert!(!is_scratch_or_temp_file(".env.example"));
        assert!(is_scratch_or_temp_file(".env.local"));
        assert!(is_scratch_or_temp_file("excalidraw.log"));
    }

    #[test]
    fn test_partition_remainder_files_covers_all_non_scratch_and_unknown_roots() {
        let files = vec![
            mock_file("crates/tsugi-core/src/engine.rs"),
            mock_file("app/index.js"),
            mock_file(".gitignore"),
            mock_file("excalidraw.log"),
        ];
        let (commits, unassigned) = partition_remainder_files(&files);
        let committed: Vec<String> = commits.iter().flat_map(|c| c.files.clone()).collect();
        assert_eq!(committed.len(), 3);
        assert!(committed.contains(&"crates/tsugi-core/src/engine.rs".to_string()));
        assert!(committed.contains(&"app/index.js".to_string()));
        assert!(committed.contains(&".gitignore".to_string()));
        assert_eq!(unassigned, vec!["excalidraw.log"]);
    }
}
