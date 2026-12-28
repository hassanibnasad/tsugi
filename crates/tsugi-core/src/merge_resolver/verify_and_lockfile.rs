#[allow(unused_imports)]
use super::*;

// Repo Verification Auto-Detection & Windows-Safe Execution (Phase 2A)
// ─────────────────────────────────────────────────────────────────────────────

pub(super) const VERIFY_TIMEOUT_SECS: u64 = 120;
pub(super) const LOCKFILE_REGEN_TIMEOUT_SECS: u64 = 30;
pub(super) const REPAIR_MAX_FILES: usize = 20;
pub(super) const REPAIR_MAX_FILE_BYTES: usize = 512 * 1024;
pub(super) const REPAIR_MAX_TOOL_TURNS_PER_ITER: usize = 8;
pub const MAX_TARGETED_VERIFICATIONS: usize = 8;

pub(super) const ESCALATED_WHOLE_FILE_PROMPT: &str = r#"You are tsugi, an enterprise-grade 3-way Git merge conflict resolver.
You receive a full conflicted file, 3-way stage blobs (:1: base, :2: ours, :3: theirs), all conflict hunks, incoming commits, and sibling conflicted files.
You also have bounded read-only codebase tools (`read_file`, `search_code`, `git_show_commit`, `list_all_conflicts`) if you need to check callers, imports, or recent commit context.
Synthesize the complete, conflict-marker-free file content so all changes integrate cleanly and compile/pass tests together.

Rules:
1. Call `submit_merge_resolution` with `rationale`, `resolved_code` (the FULL file contents), and `confidence`.
2. NEVER include `<<<<<<<`, `|||||||`, `=======`, or `>>>>>>>` markers in `resolved_code`.
3. Preserve unrelated code in the file accurately; do not omit existing functions or imports."#;

pub(super) const ESCALATED_HUNK_PROMPT: &str = r#"You are tsugi, an enterprise-grade 3-way Git merge conflict resolver.
You receive a large file's conflicted hunk with expanded surrounding context, 3-way ancestor/ours/theirs windows, incoming commits, and sibling conflicted files.
You also have bounded read-only codebase tools (`read_file`, `search_code`, `git_show_commit`, `list_all_conflicts`) if needed before submitting.
Synthesize the exact merged replacement lines for this conflicted hunk only.

Rules:
1. Call `submit_merge_resolution` with `rationale`, `resolved_code` (the replacement lines for THIS hunk only), and `confidence`.
2. NEVER include `<<<<<<<`, `|||||||`, `=======`, or `>>>>>>>` markers in `resolved_code`.
3. Preserve surrounding indentation and syntax."#;

pub(super) const REPAIR_SYSTEM_PROMPT: &str = r#"You are tsugi, an autonomous repository verification repair agent.
A batch 3-way merge resolution was applied across conflicted files, and repo-wide verification failed.
Diagnose compiler, typecheck, import, signature, or test errors from the verification output and fix them using tools:
- `read_file`: read lines from repository files (up to 400 lines / 32 KiB)
- `list_files`: list tracked and non-ignored untracked files (respects `.gitignore`), with optional directory and glob filter
- `search_code`: search repository files for a literal substring or extended regex (`regex: true`, `case_insensitive: true`)
- `git_show_commit`: inspect a single commit's metadata and diff
- `list_all_conflicts`: list active repository conflicts
- `git_inspect`: run a strictly read-only git command
- `patch_repo_file`: replace an exact unique substring in a repository file
- `write_repo_file`: write complete content to a repository file (only when creating a file or replacing a whole file cleanly)
- `finish_repair`: call once edits for this iteration are complete and verification should re-run

Rules:
1. Only edit repository-relative source/config files needed to fix the verification failure.
2. NEVER emit `<<<<<<<`, `|||||||`, `=======`, or `>>>>>>>` conflict markers.
3. NEVER edit `.git/` or generated lockfiles."#;

/// Origin of a detected repository verification command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerificationSource {
    ExplicitConfig,
    CargoToml,
    PackageJson,
    PyprojectToml,
    GoMod,
}

/// Resolved verification command and where it originated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationPlan {
    pub command: String,
    pub source: VerificationSource,
}

/// Targeted verification command scoped to a specific working directory (monorepo-aware).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationTarget {
    pub command: String,
    pub working_dir: std::path::PathBuf,
    pub source: VerificationSource,
    pub package_label: Option<String>,
}

/// Outcome of executing a repository verification command.
#[derive(Debug, Clone)]
pub struct VerifyOutcome {
    pub passed: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl VerifyOutcome {
    pub fn combined_output_tail(&self, max_chars: usize) -> String {
        let mut combined = String::new();
        if !self.stderr.trim().is_empty() {
            combined.push_str("STDERR:\n");
            combined.push_str(self.stderr.trim());
        }
        if !self.stdout.trim().is_empty() {
            if !combined.is_empty() {
                combined.push_str("\n\n");
            }
            combined.push_str("STDOUT:\n");
            combined.push_str(self.stdout.trim());
        }
        if combined.is_empty() {
            return format!("(no output; exit_code={:?})", self.exit_code);
        }
        let total = combined.chars().count();
        if total <= max_chars {
            return combined;
        }
        let skip = total - max_chars;
        let tail: String = combined.chars().skip(skip).collect();
        format!("... (earlier output truncated)\n{tail}")
    }
}

fn strip_windows_verbatim_prefix(path: &Path) -> std::path::PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        std::path::PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        std::path::PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

fn canonicalize_clean(path: &Path) -> Option<std::path::PathBuf> {
    std::fs::canonicalize(path)
        .ok()
        .map(|p| strip_windows_verbatim_prefix(&p))
}

fn find_venv_pytest(base_dir: &Path) -> Option<std::path::PathBuf> {
    let win_venv = base_dir.join(".venv").join("Scripts").join("pytest.exe");
    let unix_venv = base_dir.join(".venv").join("bin").join("pytest");
    if cfg!(windows) {
        if win_venv.is_file() {
            Some(win_venv)
        } else if unix_venv.is_file() {
            Some(unix_venv)
        } else {
            None
        }
    } else if unix_venv.is_file() {
        Some(unix_venv)
    } else if win_venv.is_file() {
        Some(win_venv)
    } else {
        None
    }
}

fn detect_pyproject_verify_cmd(manifest_dir: &Path, repo_path: &Path) -> String {
    let win_local = manifest_dir.join(".venv").join("Scripts").join("pytest.exe");
    let unix_local = manifest_dir.join(".venv").join("bin").join("pytest");
    if cfg!(windows) {
        if win_local.is_file() {
            return ".venv/Scripts/pytest.exe".to_string();
        }
        if unix_local.is_file() {
            return ".venv/bin/pytest".to_string();
        }
    } else {
        if unix_local.is_file() {
            return ".venv/bin/pytest".to_string();
        }
        if win_local.is_file() {
            return ".venv/Scripts/pytest.exe".to_string();
        }
    }

    let same_dir = manifest_dir == repo_path
        || matches!(
            (canonicalize_clean(manifest_dir), canonicalize_clean(repo_path)),
            (Some(a), Some(b)) if a == b
        );
    if !same_dir && let Some(root_pytest) = find_venv_pytest(repo_path) {
        let resolved = canonicalize_clean(&root_pytest).unwrap_or(root_pytest);
        let rendered = resolved.to_string_lossy();
        if rendered.chars().any(char::is_whitespace) {
            return format!("\"{rendered}\"");
        }
        return rendered.into_owned();
    }

    "pytest".to_string()
}

/// Detect the repository-wide verification command from explicit config or project manifests.
pub fn detect_repo_verification(repo_path: &Path, config: &TsugiConfig) -> Option<VerificationPlan> {
    if let Some(ref explicit) = config.conflict_verify_cmd {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Some(VerificationPlan {
                command: trimmed.to_string(),
                source: VerificationSource::ExplicitConfig,
            });
        }
    }

    if !config.auto_detect_verify_cmd {
        return None;
    }

    if repo_path.join("Cargo.toml").is_file() {
        return Some(VerificationPlan {
            command: "cargo check --all-targets".to_string(),
            source: VerificationSource::CargoToml,
        });
    }

    let pkg_json_path = repo_path.join("package.json");
    if pkg_json_path.is_file()
        && let Some(cmd) = detect_package_json_verify_cmd(repo_path, &pkg_json_path)
    {
        return Some(VerificationPlan {
            command: cmd,
            source: VerificationSource::PackageJson,
        });
    }

    if repo_path.join("pyproject.toml").is_file() {
        let cmd = detect_pyproject_verify_cmd(repo_path, repo_path);
        return Some(VerificationPlan {
            command: cmd,
            source: VerificationSource::PyprojectToml,
        });
    }

    if repo_path.join("go.mod").is_file() {
        return Some(VerificationPlan {
            command: "go test ./...".to_string(),
            source: VerificationSource::GoMod,
        });
    }

    None
}

#[derive(Debug, Default)]
struct CargoManifestInfo {
    has_workspace: bool,
    package_name: Option<String>,
}

fn strip_toml_line_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        match ch {
            '"' => in_double = true,
            '\'' => in_single = true,
            '#' => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn parse_toml_quoted_string(val: &str) -> Option<String> {
    let trimmed = val.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        return Some(rest[..end].to_string());
    }
    if let Some(rest) = trimmed.strip_prefix('\'') {
        let end = rest.find('\'')?;
        return Some(rest[..end].to_string());
    }
    None
}

fn parse_cargo_manifest_info_str(content: &str) -> CargoManifestInfo {
    let mut info = CargoManifestInfo::default();
    let mut current_section = String::new();

    for raw_line in content.lines() {
        let line = strip_toml_line_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("[[") && line.ends_with("]]") {
            current_section = "__array__".to_string();
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let inner = &line[1..line.len() - 1];
            current_section = inner
                .split('.')
                .map(str::trim)
                .collect::<Vec<_>>()
                .join(".");
            if current_section == "workspace" || current_section.starts_with("workspace.") {
                info.has_workspace = true;
            }
            continue;
        }

        if current_section == "package"
            && let Some((lhs, rhs)) = line.split_once('=')
            && lhs.trim() == "name"
            && let Some(pkg) = parse_toml_quoted_string(rhs)
            && !pkg.is_empty()
            && pkg
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            info.package_name = Some(pkg);
        }
    }

    info
}

fn parse_cargo_manifest_info(cargo_toml_path: &Path) -> Option<CargoManifestInfo> {
    let raw = std::fs::read_to_string(cargo_toml_path).ok()?;
    Some(parse_cargo_manifest_info_str(&raw))
}

enum MatchedManifest {
    CargoToml,
    PackageJson(String),
    PyprojectToml(String),
    GoMod,
}

fn detect_manifest_in_dir(dir: &Path, repo_path: &Path) -> Option<MatchedManifest> {
    if dir.join("Cargo.toml").is_file() {
        return Some(MatchedManifest::CargoToml);
    }
    let pkg_json_path = dir.join("package.json");
    if pkg_json_path.is_file()
        && let Some(cmd) = detect_package_json_verify_cmd(dir, &pkg_json_path)
    {
        return Some(MatchedManifest::PackageJson(cmd));
    }
    if dir.join("pyproject.toml").is_file() {
        let cmd = detect_pyproject_verify_cmd(dir, repo_path);
        return Some(MatchedManifest::PyprojectToml(cmd));
    }
    if dir.join("go.mod").is_file() {
        return Some(MatchedManifest::GoMod);
    }
    None
}

fn relative_package_label(repo_path: &Path, manifest_dir: &Path) -> Option<String> {
    let rel = manifest_dir.strip_prefix(repo_path).ok().or_else(|| {
        let cr = canonicalize_clean(repo_path)?;
        let cd = canonicalize_clean(manifest_dir)?;
        let _ = cd.strip_prefix(&cr).ok()?;
        None
    });
    let rel_buf = match rel {
        Some(r) => r.to_path_buf(),
        None => {
            let cr = canonicalize_clean(repo_path)?;
            let cd = canonicalize_clean(manifest_dir)?;
            cd.strip_prefix(&cr).ok()?.to_path_buf()
        }
    };
    let s = rel_buf.to_string_lossy().replace('\\', "/");
    let trimmed = s.trim_matches('/');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn root_verification_fallback(repo_path: &Path, config: &TsugiConfig) -> Vec<VerificationTarget> {
    detect_repo_verification(repo_path, config)
        .map(|plan| {
            vec![VerificationTarget {
                command: plan.command,
                working_dir: repo_path.to_path_buf(),
                source: plan.source,
                package_label: None,
            }]
        })
        .unwrap_or_default()
}

/// Detect targeted verification commands scoped to the packages owning `affected_paths`.
///
/// Preserves explicit `conflict_verify_cmd` overrides and `auto_detect_verify_cmd = false`,
/// scopes Cargo workspace sub-crates via `cargo check -p ... --all-targets` at repo root,
/// scopes sub-packages (`package.json`, `pyproject.toml`, `go.mod`, standalone `Cargo.toml`)
/// to their manifest directory, deduplicates by `(working_dir, command)`, and falls back to
/// `detect_repo_verification` when zero or more than `MAX_TARGETED_VERIFICATIONS` match.
pub fn detect_targeted_verifications(
    repo_path: &Path,
    affected_paths: &[String],
    config: &TsugiConfig,
) -> Vec<VerificationTarget> {
    if let Some(ref explicit) = config.conflict_verify_cmd {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return vec![VerificationTarget {
                command: trimmed.to_string(),
                working_dir: repo_path.to_path_buf(),
                source: VerificationSource::ExplicitConfig,
                package_label: None,
            }];
        }
    }

    if !config.auto_detect_verify_cmd {
        return Vec::new();
    }

    if affected_paths.is_empty() {
        return root_verification_fallback(repo_path, config);
    }

    let canon_root = canonicalize_clean(repo_path);
    let root_cargo_path = repo_path.join("Cargo.toml");
    let root_cargo_info = if root_cargo_path.is_file() {
        parse_cargo_manifest_info(&root_cargo_path)
    } else {
        None
    };
    let root_is_workspace = root_cargo_info.as_ref().is_some_and(|i| i.has_workspace);

    let mut root_cargo_touched = false;
    let mut hybrid_root_pkg_touched: Option<String> = None;
    let mut cargo_workspace_pkgs: BTreeSet<String> = BTreeSet::new();
    let mut cargo_workspace_unscoped = false;
    let mut targets: Vec<VerificationTarget> = Vec::new();
    let mut matched_any = false;

    for raw_rel in affected_paths {
        let rel_norm = raw_rel.trim().replace('\\', "/");
        if rel_norm.is_empty()
            || rel_norm.contains('\0')
            || rel_norm.starts_with('/')
            || (rel_norm.len() >= 2
                && rel_norm.as_bytes()[0].is_ascii_alphabetic()
                && rel_norm.as_bytes()[1] == b':')
        {
            continue;
        }

        let mut clean_rel = std::path::PathBuf::new();
        let mut skip_path = false;
        for seg in rel_norm.split('/') {
            if seg.is_empty() || seg == ".." {
                skip_path = true;
                break;
            }
            if seg == "." {
                continue;
            }
            if seg.eq_ignore_ascii_case(".git") || seg == "node_modules" || seg == "target" {
                skip_path = true;
                break;
            }
            clean_rel.push(seg);
        }
        if skip_path || clean_rel.as_os_str().is_empty() {
            continue;
        }
        if guardrail::validate_repo_relative_read_path(repo_path, &rel_norm).is_err() {
            continue;
        }

        if clean_rel == Path::new("Cargo.toml") {
            root_cargo_touched = true;
        }

        let full_path = repo_path.join(&clean_rel);
        let mut cur = full_path.parent();
        while let Some(dir) = cur {
            let dir_canon = canonicalize_clean(dir);
            if let (Some(cr), Some(cd)) = (&canon_root, &dir_canon)
                && !cd.starts_with(cr)
            {
                break;
            }
            let at_root = dir == repo_path
                || matches!((&canon_root, &dir_canon), (Some(cr), Some(cd)) if cd == cr);

            if let Some(matched) = detect_manifest_in_dir(dir, repo_path) {
                matched_any = true;
                match matched {
                    MatchedManifest::CargoToml => {
                        if at_root {
                            if root_is_workspace {
                                if !root_cargo_touched
                                    && let Some(ref info) = root_cargo_info
                                    && let Some(ref root_pkg) = info.package_name
                                {
                                    hybrid_root_pkg_touched = Some(root_pkg.clone());
                                } else {
                                    cargo_workspace_unscoped = true;
                                }
                            } else {
                                targets.push(VerificationTarget {
                                    command: "cargo check --all-targets".to_string(),
                                    working_dir: repo_path.to_path_buf(),
                                    source: VerificationSource::CargoToml,
                                    package_label: None,
                                });
                            }
                        } else if root_is_workspace {
                            if let Some(pkg) = parse_cargo_manifest_info(&dir.join("Cargo.toml"))
                                .and_then(|i| i.package_name)
                            {
                                cargo_workspace_pkgs.insert(pkg);
                            } else {
                                cargo_workspace_unscoped = true;
                            }
                        } else {
                            targets.push(VerificationTarget {
                                command: "cargo check --all-targets".to_string(),
                                working_dir: dir.to_path_buf(),
                                source: VerificationSource::CargoToml,
                                package_label: relative_package_label(repo_path, dir),
                            });
                        }
                    }
                    MatchedManifest::PackageJson(cmd) => {
                        targets.push(VerificationTarget {
                            command: cmd,
                            working_dir: dir.to_path_buf(),
                            source: VerificationSource::PackageJson,
                            package_label: if at_root {
                                None
                            } else {
                                relative_package_label(repo_path, dir)
                            },
                        });
                    }
                    MatchedManifest::PyprojectToml(cmd) => {
                        targets.push(VerificationTarget {
                            command: cmd,
                            working_dir: dir.to_path_buf(),
                            source: VerificationSource::PyprojectToml,
                            package_label: if at_root {
                                None
                            } else {
                                relative_package_label(repo_path, dir)
                            },
                        });
                    }
                    MatchedManifest::GoMod => {
                        targets.push(VerificationTarget {
                            command: "go test ./...".to_string(),
                            working_dir: dir.to_path_buf(),
                            source: VerificationSource::GoMod,
                            package_label: if at_root {
                                None
                            } else {
                                relative_package_label(repo_path, dir)
                            },
                        });
                    }
                }
                break;
            }

            if at_root {
                break;
            }
            cur = dir.parent();
        }
    }

    if root_is_workspace {
        if let Some(root_pkg) = hybrid_root_pkg_touched {
            if !root_cargo_touched && !cargo_workspace_unscoped && !cargo_workspace_pkgs.is_empty()
            {
                cargo_workspace_pkgs.insert(root_pkg);
            } else {
                cargo_workspace_unscoped = true;
            }
        }
        if root_cargo_touched || cargo_workspace_unscoped {
            targets.push(VerificationTarget {
                command: "cargo check --all-targets".to_string(),
                working_dir: repo_path.to_path_buf(),
                source: VerificationSource::CargoToml,
                package_label: None,
            });
        } else if !cargo_workspace_pkgs.is_empty() {
            let pkgs: Vec<String> = cargo_workspace_pkgs.into_iter().collect();
            let p_flags = pkgs
                .iter()
                .map(|p| format!("-p {p}"))
                .collect::<Vec<_>>()
                .join(" ");
            targets.push(VerificationTarget {
                command: format!("cargo check {p_flags} --all-targets"),
                working_dir: repo_path.to_path_buf(),
                source: VerificationSource::CargoToml,
                package_label: Some(pkgs.join(", ")),
            });
        }
    }

    if !matched_any || targets.is_empty() {
        return root_verification_fallback(repo_path, config);
    }

    // Deterministic sort & deduplication by (canonical working_dir, command)
    targets.sort_by(|a, b| {
        let a_dir = canonicalize_clean(&a.working_dir).unwrap_or_else(|| a.working_dir.clone());
        let b_dir = canonicalize_clean(&b.working_dir).unwrap_or_else(|| b.working_dir.clone());
        a_dir.cmp(&b_dir).then_with(|| a.command.cmp(&b.command))
    });

    let mut seen = BTreeSet::new();
    let mut deduped = Vec::with_capacity(targets.len());
    for target in targets {
        let key_dir =
            canonicalize_clean(&target.working_dir).unwrap_or_else(|| target.working_dir.clone());
        if seen.insert((key_dir, target.command.clone())) {
            deduped.push(target);
        }
    }

    if deduped.is_empty() || deduped.len() > MAX_TARGETED_VERIFICATIONS {
        return root_verification_fallback(repo_path, config);
    }

    deduped
}

/// Format a single `VerificationTarget` with its optional package label.
pub fn format_verification_target_label(target: &VerificationTarget) -> String {
    match target.package_label {
        Some(ref label) => format!("[{label}] {}", target.command),
        None => target.command.clone(),
    }
}

/// Format a list of `VerificationTarget`s into a compact human-readable summary string.
pub fn format_verification_targets_summary(targets: &[VerificationTarget]) -> String {
    targets
        .iter()
        .map(format_verification_target_label)
        .collect::<Vec<_>>()
        .join("; ")
}

pub(super) fn detect_package_json_verify_cmd(repo_path: &Path, pkg_json_path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(pkg_json_path).ok()?;
    let json: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let scripts = json.get("scripts")?.as_object()?;

    let pm = if repo_path.join("pnpm-lock.yaml").is_file() {
        "pnpm"
    } else if repo_path.join("yarn.lock").is_file() {
        "yarn"
    } else if repo_path.join("bun.lock").is_file() || repo_path.join("bun.lockb").is_file() {
        "bun"
    } else {
        "npm"
    };

    for key in ["typecheck", "check", "build"] {
        if let Some(script) = scripts.get(key).and_then(|v| v.as_str())
            && !script.trim().is_empty()
        {
            return Some(format!("{pm} run {key}"));
        }
    }

    if let Some(test_script) = scripts.get("test").and_then(|v| v.as_str()) {
        let trimmed = test_script.trim();
        let is_npm_placeholder = trimmed == r#"echo "Error: no test specified" && exit 1"#
            || trimmed.contains("Error: no test specified");
        if !trimmed.is_empty() && !is_npm_placeholder {
            if pm == "bun" {
                return Some("bun run test".to_string());
            }
            return Some(format!("{pm} test"));
        }
    }

    None
}

/// Split a verification command string on unquoted `&&` and tokenize each segment
/// in a Windows-safe manner (preserving unquoted backslashes; `.cmd` fallback handled by `executor`).
pub(super) fn split_verify_command_chain(cmd: &str) -> Result<Vec<Vec<String>>, TsugiError> {
    let raw_segments = executor::split_chain_segments(
        cmd,
        executor::ChainSplitPolicy {
            forbid_shell_ops: false,
            allow_literal_backslash: true,
        },
    )?;

    let mut parsed = Vec::with_capacity(raw_segments.len());
    for seg in raw_segments {
        let mut tokens = tokenize_verify_segment(&seg)?;
        if tokens.is_empty() {
            return Err(TsugiError::ExecutionFailed {
                cmd: cmd.to_string(),
                reason: "Empty command segment in verification command".to_string(),
            });
        }
        if cfg!(windows)
            && let Some(first) = executor::normalize_windows_program_candidates(&tokens[0])
                .into_iter()
                .next()
        {
            tokens[0] = first;
        }
        parsed.push(tokens);
    }

    Ok(parsed)
}

pub(super) fn tokenize_verify_segment(seg: &str) -> Result<Vec<String>, TsugiError> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = seg.chars().peekable();

    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                current.push(c);
            }
            continue;
        }

        if in_double {
            if c == '\\' && chars.peek() == Some(&'"') {
                chars.next();
                current.push('"');
            } else if c == '"' {
                in_double = false;
            } else {
                current.push(c);
            }
            continue;
        }

        if c.is_whitespace() {
            if in_token {
                tokens.push(std::mem::take(&mut current));
                in_token = false;
            }
            continue;
        }

        in_token = true;
        if c == '\'' {
            in_single = true;
        } else if c == '"' {
            in_double = true;
        } else {
            current.push(c);
        }
    }

    if in_single || in_double {
        return Err(TsugiError::ExecutionFailed {
            cmd: seg.to_string(),
            reason: "Unclosed quote in verification segment".to_string(),
        });
    }

    if in_token {
        tokens.push(current);
    }

    Ok(tokens)
}

pub(super) fn run_verification_command(repo_path: &Path, cmd: &str) -> Result<VerifyOutcome, TsugiError> {
    let segments = split_verify_command_chain(cmd)?;
    let timeout = Duration::from_secs(VERIFY_TIMEOUT_SECS);
    let mut all_stdout = String::new();
    let mut all_stderr = String::new();

    for parts in segments {
        let spec = ProcessSpec {
            program: &parts[0],
            args: &parts[1..],
            cwd: repo_path,
            timeout,
            env: &[("CI", "true")],
            non_interactive_git: false,
            max_stdout_bytes: None,
            max_stderr_bytes: None,
            windows_cmd_fallback: true,
            stdin_bytes: None,
        };
        let raw = match executor::run_process(&spec, CaptureMode::RawBytes) {
            Ok(r) => r,
            Err(e) => {
                if !all_stderr.is_empty() {
                    all_stderr.push('\n');
                }
                all_stderr.push_str(&format!("Failed to spawn '{}': {e}", parts[0]));
                return Ok(VerifyOutcome {
                    passed: false,
                    exit_code: None,
                    stdout: all_stdout,
                    stderr: all_stderr,
                });
            }
        };

        all_stdout.push_str(&String::from_utf8_lossy(&raw.stdout));
        all_stderr.push_str(&String::from_utf8_lossy(&raw.stderr));

        if raw.timed_out {
            all_stderr.push_str(&format!(
                "\nVerification command '{}' timed out after {}s",
                cmd,
                timeout.as_secs()
            ));
            return Ok(VerifyOutcome {
                passed: false,
                exit_code: None,
                stdout: all_stdout,
                stderr: all_stderr,
            });
        }

        let Some(status) = raw.status else {
            return Ok(VerifyOutcome {
                passed: false,
                exit_code: None,
                stdout: all_stdout,
                stderr: all_stderr,
            });
        };

        if !status.success() {
            return Ok(VerifyOutcome {
                passed: false,
                exit_code: status.code(),
                stdout: all_stdout,
                stderr: all_stderr,
            });
        }
    }

    Ok(VerifyOutcome {
        passed: true,
        exit_code: Some(0),
        stdout: all_stdout,
        stderr: all_stderr,
    })
}

/// Execute targeted verification commands sequentially in their scoped `working_dir`,
/// short-circuiting on the first failed target with label + output context.
pub fn run_verification_targets(
    targets: &[VerificationTarget],
) -> Result<(bool, String, VerifyOutcome), TsugiError> {
    if targets.is_empty() {
        return Ok((
            true,
            String::new(),
            VerifyOutcome {
                passed: true,
                exit_code: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            },
        ));
    }

    let summary = format_verification_targets_summary(targets);
    let mut agg_stdout = String::new();
    let mut agg_stderr = String::new();

    for target in targets {
        let label = format_verification_target_label(target);
        let outcome = run_verification_command(&target.working_dir, &target.command)?;
        if !outcome.passed {
            let mut fail_stderr = format!(
                "[Verification failed: {label} (cwd: {})]",
                target.working_dir.display()
            );
            if !outcome.stderr.trim().is_empty() {
                fail_stderr.push('\n');
                fail_stderr.push_str(outcome.stderr.trim());
            }
            return Ok((
                false,
                label,
                VerifyOutcome {
                    passed: false,
                    exit_code: outcome.exit_code,
                    stdout: outcome.stdout,
                    stderr: fail_stderr,
                },
            ));
        }

        if !outcome.stdout.trim().is_empty() {
            if !agg_stdout.is_empty() {
                agg_stdout.push('\n');
            }
            if targets.len() > 1 {
                agg_stdout.push_str(&format!("[{label}]\n"));
            }
            agg_stdout.push_str(outcome.stdout.trim());
        }
        if !outcome.stderr.trim().is_empty() {
            if !agg_stderr.is_empty() {
                agg_stderr.push('\n');
            }
            if targets.len() > 1 {
                agg_stderr.push_str(&format!("[{label}]\n"));
            }
            agg_stderr.push_str(outcome.stderr.trim());
        }
    }

    Ok((
        true,
        summary,
        VerifyOutcome {
            passed: true,
            exit_code: Some(0),
            stdout: agg_stdout,
            stderr: agg_stderr,
        },
    ))
}

// ─────────────────────────────────────────────────────────────────────────────
// Phase 2A: Two-Phase Batch Conflict Synthesis, Apply, Verify & Bounded Repair
// ─────────────────────────────────────────────────────────────────────────────

/// Outcome of handling a single conflicted generated lockfile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockfileOutcome {
    pub path: String,
    pub regenerated: bool,
    pub command: Option<String>,
    pub note: String,
}

/// Output of Phase 1 read-only conflict synthesis across a batch of conflicted files.
#[derive(Debug, Clone)]
pub struct BatchSynthesisPlan {
    pub syntheses: Vec<MergeSynthesis>,
    pub lockfiles: Vec<ConflictEntry>,
    pub skipped_tree_conflicts: Vec<ConflictEntry>,
    pub deterministic_files: Vec<String>,
}

/// Summary of a completed (or rolled-back) batch merge + verification + repair transaction.
#[derive(Debug, Clone)]
pub struct BatchMergeResult {
    pub resolved_files: Vec<String>,
    pub repair_files: Vec<String>,
    pub lockfiles_handled: Vec<String>,
    pub lockfile_outcomes: Vec<LockfileOutcome>,
    pub deterministic_files: Vec<String>,
    pub verify_command: Option<String>,
    pub repair_iterations_used: usize,
    pub rolled_back: bool,
}


pub(super) fn find_cargo_manifest_in_ancestors(lock_dir: &Path, repo_root: &Path) -> bool {
    let canon_root = std::fs::canonicalize(repo_root).ok();
    let mut cur = Some(lock_dir);
    while let Some(dir) = cur {
        if dir.join("Cargo.toml").is_file() {
            return true;
        }
        if let Some(ref cr) = canon_root
            && std::fs::canonicalize(dir).ok().as_ref() == Some(cr)
        {
            break;
        }
        if dir == repo_root {
            break;
        }
        cur = dir.parent();
    }
    false
}

pub(super) fn run_lockfile_regen_command(
    lock_dir: &Path,
    prog: &str,
    args: &[&str],
) -> Result<(), String> {
    let owned_args: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let spec = ProcessSpec {
        program: prog,
        args: &owned_args,
        cwd: lock_dir,
        timeout: Duration::from_secs(LOCKFILE_REGEN_TIMEOUT_SECS),
        env: &[("CI", "true")],
        non_interactive_git: false,
        max_stdout_bytes: Some(0),
        max_stderr_bytes: Some(4096),
        windows_cmd_fallback: true,
        stdin_bytes: None,
    };

    let raw = executor::run_process(&spec, CaptureMode::RawBytes).map_err(|e| e.to_string())?;
    if raw.timed_out {
        return Err(format!("timed out after {LOCKFILE_REGEN_TIMEOUT_SECS}s"));
    }

    match raw.status {
        Some(st) if st.success() => Ok(()),
        Some(st) => {
            let stderr_buf = String::from_utf8_lossy(&raw.stderr);
            let detail = stderr_buf.trim();
            if detail.is_empty() {
                Err(format!("exited with status {:?}", st.code()))
            } else {
                Err(clip_chars(detail, 240))
            }
        }
        None => Err("failed to obtain exit status".to_string()),
    }
}

pub(super) fn resolve_lockfile_regen_spec(
    file_name_lower: &str,
    lock_dir: &Path,
    repo_path: &Path,
) -> Option<(&'static str, Vec<&'static str>, &'static str)> {
    let spec = crate::conflict_facts::find_lockfile_spec(file_name_lower)?;
    let has_manifest = if spec.search_ancestors {
        find_cargo_manifest_in_ancestors(lock_dir, repo_path)
    } else {
        lock_dir.join(spec.manifest_name).is_file()
    };
    if !has_manifest {
        return None;
    }
    Some((spec.prog, spec.args.to_vec(), spec.display_cmd))
}

pub(super) fn handle_conflicted_lockfile(
    repo_path: &Path,
    rel_path: &str,
) -> Result<LockfileOutcome, TsugiError> {
    // Step 0: Validate repository-relative read path before invoking git or package managers
    let validated_path = guardrail::validate_repo_relative_read_path(repo_path, rel_path)?;
    let rel_norm = rel_path.trim().replace('\\', "/");

    // Step 1: Clear conflict markers via checkout --ours (fallback --theirs, fallback git rm -f)
    let mut cleared_by_rm = false;
    let ours_out =
        executor::run_git_args(repo_path, &["checkout", "--ours", "--", rel_path], 60).map_err(
            |e| TsugiError::ExecutionFailed {
                cmd: format!("git checkout --ours -- {rel_path}"),
                reason: e.to_string(),
            },
        )?;

    if !ours_out.success {
        let theirs_out =
            executor::run_git_args(repo_path, &["checkout", "--theirs", "--", rel_path], 60)
                .map_err(|e| TsugiError::ExecutionFailed {
                    cmd: format!("git checkout --theirs -- {rel_path}"),
                    reason: e.to_string(),
                })?;

        if !theirs_out.success {
            let rm_out = executor::run_git_args(repo_path, &["rm", "-f", "--", rel_path], 60)
                .map_err(|e| TsugiError::ExecutionFailed {
                    cmd: format!("git rm -f -- {rel_path}"),
                    reason: e.to_string(),
                })?;
            if !rm_out.success {
                return Err(TsugiError::ExecutionFailed {
                    cmd: format!("handle lockfile {rel_path}"),
                    reason: rm_out.stderr.trim().to_string(),
                });
            }
            cleared_by_rm = true;
        }
    }

    if cleared_by_rm || !validated_path.exists() {
        return Ok(LockfileOutcome {
            path: rel_norm,
            regenerated: false,
            command: None,
            note: "cleared lockfile via `git rm -f`".to_string(),
        });
    }

    // Step 2: Snapshot clean marker-free bytes (plus go.mod for go.sum)
    let clean_backup = std::fs::read(&validated_path).map_err(|e| TsugiError::ExecutionFailed {
        cmd: format!("read {rel_path}"),
        reason: e.to_string(),
    })?;

    let file_name_lower = Path::new(&rel_norm)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&rel_norm)
        .to_ascii_lowercase();
    let lock_dir = validated_path.parent().unwrap_or(repo_path);
    let go_mod_path = lock_dir.join("go.mod");
    let go_mod_backup = if file_name_lower == "go.sum" {
        std::fs::read(&go_mod_path).ok()
    } else {
        None
    };

    // Step 3: Run mapped package-manager regeneration command if manifest exists
    let Some((prog, args, cmd_display)) =
        resolve_lockfile_regen_spec(&file_name_lower, lock_dir, repo_path)
    else {
        return Ok(LockfileOutcome {
            path: rel_norm,
            regenerated: false,
            command: None,
            note: "markers cleared (--ours); manifest not found for regeneration".to_string(),
        });
    };

    let regen_res = if file_name_lower == "cargo.lock" {
        match run_lockfile_regen_command(lock_dir, "cargo", &["generate-lockfile", "--offline"]) {
            Ok(()) => Ok(()),
            Err(_) => run_lockfile_regen_command(lock_dir, prog, &args),
        }
    } else {
        run_lockfile_regen_command(lock_dir, prog, &args)
    };

    // Step 4: Guard go.mod against unexpected mutation and verify marker-free lockfile output
    if let Some(ref orig_go_mod) = go_mod_backup {
        let current_go_mod = std::fs::read(&go_mod_path).ok();
        if current_go_mod.as_ref() != Some(orig_go_mod) {
            let _ = std::fs::write(&go_mod_path, orig_go_mod);
        }
    }

    match regen_res {
        Ok(()) if validated_path.is_file() => {
            let new_bytes = std::fs::read(&validated_path).unwrap_or_default();
            let has_markers = if file_name_lower == "bun.lockb" {
                false
            } else {
                contains_conflict_markers(&String::from_utf8_lossy(&new_bytes))
            };
            if !has_markers {
                Ok(LockfileOutcome {
                    path: rel_norm,
                    regenerated: true,
                    command: Some(cmd_display.to_string()),
                    note: format!("regenerated via `{cmd_display}`"),
                })
            } else {
                let _ = std::fs::write(&validated_path, &clean_backup);
                Ok(LockfileOutcome {
                    path: rel_norm,
                    regenerated: false,
                    command: Some(cmd_display.to_string()),
                    note: format!(
                        "markers cleared (--ours); restored backup after `{cmd_display}` left markers"
                    ),
                })
            }
        }
        Ok(()) => {
            let _ = std::fs::write(&validated_path, &clean_backup);
            Ok(LockfileOutcome {
                path: rel_norm,
                regenerated: false,
                command: Some(cmd_display.to_string()),
                note: format!(
                    "markers cleared (--ours); restored backup after `{cmd_display}` removed file"
                ),
            })
        }
        Err(reason) => {
            let _ = std::fs::write(&validated_path, &clean_backup);
            Ok(LockfileOutcome {
                path: rel_norm,
                regenerated: false,
                command: Some(cmd_display.to_string()),
                note: format!(
                    "markers cleared (--ours); `{cmd_display}` fallback ({reason})"
                ),
            })
        }
    }
}

