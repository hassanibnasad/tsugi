//! # Pure Conflict Facts & Lockfile Registry
//!
//! Leaf module with zero dependencies on `guardrail`, `read_tools`, `probe`, or
//! `merge_resolver`. Holds the single canonical lockfile specification table and
//! the single canonical Git conflict-marker span parser.

use std::path::Path;

/// Canonical metadata and regeneration command for a generated lockfile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockfileSpec {
    pub file_name_lower: &'static str,
    pub manifest_name: &'static str,
    pub prog: &'static str,
    pub args: &'static [&'static str],
    pub display_cmd: &'static str,
    /// If true, check ancestor directories up to repo root for `manifest_name` (Cargo workspaces).
    pub search_ancestors: bool,
}

/// Single canonical registry for all 11 supported generated lockfiles.
/// Keep `training/mine_merge_conflicts.py::LOCKFILE_NAMES` aligned with this list.
pub const LOCKFILE_SPECS: &[LockfileSpec] = &[
    LockfileSpec {
        file_name_lower: "cargo.lock",
        manifest_name: "Cargo.toml",
        prog: "cargo",
        args: &["generate-lockfile"],
        display_cmd: "cargo generate-lockfile",
        search_ancestors: true,
    },
    LockfileSpec {
        file_name_lower: "package-lock.json",
        manifest_name: "package.json",
        prog: "npm",
        args: &["install", "--package-lock-only", "--ignore-scripts"],
        display_cmd: "npm install --package-lock-only --ignore-scripts",
        search_ancestors: false,
    },
    LockfileSpec {
        file_name_lower: "pnpm-lock.yaml",
        manifest_name: "package.json",
        prog: "pnpm",
        args: &["install", "--lockfile-only", "--ignore-scripts"],
        display_cmd: "pnpm install --lockfile-only --ignore-scripts",
        search_ancestors: false,
    },
    LockfileSpec {
        file_name_lower: "yarn.lock",
        manifest_name: "package.json",
        prog: "yarn",
        args: &["install", "--mode=update-lockfile"],
        display_cmd: "yarn install --mode=update-lockfile",
        search_ancestors: false,
    },
    LockfileSpec {
        file_name_lower: "bun.lock",
        manifest_name: "package.json",
        prog: "bun",
        args: &["install", "--lockfile-only", "--ignore-scripts"],
        display_cmd: "bun install --lockfile-only --ignore-scripts",
        search_ancestors: false,
    },
    LockfileSpec {
        file_name_lower: "bun.lockb",
        manifest_name: "package.json",
        prog: "bun",
        args: &["install", "--lockfile-only", "--ignore-scripts"],
        display_cmd: "bun install --lockfile-only --ignore-scripts",
        search_ancestors: false,
    },
    LockfileSpec {
        file_name_lower: "poetry.lock",
        manifest_name: "pyproject.toml",
        prog: "poetry",
        args: &["lock"],
        display_cmd: "poetry lock",
        search_ancestors: false,
    },
    LockfileSpec {
        file_name_lower: "pipfile.lock",
        manifest_name: "Pipfile",
        prog: "pipenv",
        args: &["lock"],
        display_cmd: "pipenv lock",
        search_ancestors: false,
    },
    LockfileSpec {
        file_name_lower: "uv.lock",
        manifest_name: "pyproject.toml",
        prog: "uv",
        args: &["lock"],
        display_cmd: "uv lock",
        search_ancestors: false,
    },
    LockfileSpec {
        file_name_lower: "go.sum",
        manifest_name: "go.mod",
        prog: "go",
        args: &["mod", "tidy"],
        display_cmd: "go mod tidy",
        search_ancestors: false,
    },
    LockfileSpec {
        file_name_lower: "gemfile.lock",
        manifest_name: "Gemfile",
        prog: "bundle",
        args: &["lock"],
        display_cmd: "bundle lock",
        search_ancestors: false,
    },
];

/// Look up the canonical lockfile spec by repository-relative path or basename.
pub fn find_lockfile_spec(rel_path: &str) -> Option<&'static LockfileSpec> {
    let file_name = Path::new(rel_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(rel_path);
    let lower = file_name.to_ascii_lowercase();
    LOCKFILE_SPECS
        .iter()
        .find(|spec| spec.file_name_lower == lower)
}

/// Return true if `rel_path` names a known generated lockfile.
pub fn is_generated_lockfile(rel_path: &str) -> bool {
    find_lockfile_spec(rel_path).is_some()
}

/// Build the canonical user-facing advisory message for a handled lockfile.
pub fn lockfile_advisory(rel_path: &str, verify_command: Option<&str>) -> String {
    match find_lockfile_spec(rel_path) {
        Some(spec) if spec.file_name_lower == "cargo.lock" => {
            if verify_command.is_some_and(|c| c.contains("cargo")) {
                format!(
                    "{rel_path}: conflict markers cleared (--ours) and refreshed against Cargo.toml during cargo verification"
                )
            } else {
                format!(
                    "{rel_path}: conflict markers cleared (--ours); run `{}` if {} dependencies changed",
                    spec.display_cmd, spec.manifest_name
                )
            }
        }
        Some(spec) => format!(
            "{rel_path}: conflict markers cleared (--ours); run `{}` if {} dependencies changed",
            spec.display_cmd, spec.manifest_name
        ),
        None => format!(
            "{rel_path}: generated lockfile markers cleared (--ours); regenerate via your package manager if needed"
        ),
    }
}

/// Parsed conflict block covering both standard 2-way and `diff3` (`|||||||`) markers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictSpan {
    pub start_line: usize,
    pub end_line: usize, // exclusive
    pub ours_label: String,
    pub theirs_label: String,
    pub has_diff3_base: bool,
    pub base_lines: Vec<String>,
    pub ours_lines: Vec<String>,
    pub theirs_lines: Vec<String>,
}

/// Check whether `text` still contains Git conflict marker prefixes at the start of any line.
pub fn contains_conflict_markers(text: &str) -> bool {
    text.lines().any(|line| {
        line.starts_with("<<<<<<<")
            || line.starts_with("|||||||")
            || line.starts_with("=======")
            || line.starts_with(">>>>>>>")
    })
}

/// Parse all `<<<<<<<` ... `>>>>>>>` spans in a working tree file.
pub fn parse_conflict_spans(lines: &[&str]) -> Vec<ConflictSpan> {
    #[derive(PartialEq, Eq)]
    enum State {
        Outside,
        Ours,
        Base,
        Theirs,
    }

    let mut spans = Vec::new();
    let mut state = State::Outside;
    let mut start_line = 0;
    let mut ours_label = String::new();
    let mut has_diff3_base = false;
    let mut base_lines = Vec::new();
    let mut ours_lines = Vec::new();
    let mut theirs_lines = Vec::new();

    for (idx, line) in lines.iter().enumerate() {
        if line.starts_with("<<<<<<<") {
            state = State::Ours;
            start_line = idx;
            ours_label = line.trim_start_matches("<<<<<<<").trim().to_string();
            has_diff3_base = false;
            base_lines.clear();
            ours_lines.clear();
            theirs_lines.clear();
            continue;
        }
        match state {
            State::Outside => {}
            State::Ours if line.starts_with("|||||||") => {
                has_diff3_base = true;
                state = State::Base;
            }
            State::Ours | State::Base if line.starts_with("=======") => state = State::Theirs,
            State::Theirs if line.starts_with(">>>>>>>") => {
                let theirs_label = line.trim_start_matches(">>>>>>>").trim().to_string();
                spans.push(ConflictSpan {
                    start_line,
                    end_line: idx + 1,
                    ours_label: std::mem::take(&mut ours_label),
                    theirs_label,
                    has_diff3_base,
                    base_lines: std::mem::take(&mut base_lines),
                    ours_lines: std::mem::take(&mut ours_lines),
                    theirs_lines: std::mem::take(&mut theirs_lines),
                });
                state = State::Outside;
            }
            State::Ours => ours_lines.push((*line).to_string()),
            State::Base => base_lines.push((*line).to_string()),
            State::Theirs => theirs_lines.push((*line).to_string()),
        }
    }

    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lockfile_specs_cover_all_11_canonical_entries_and_advisories() {
        assert_eq!(LOCKFILE_SPECS.len(), 11);
        for spec in LOCKFILE_SPECS {
            assert!(is_generated_lockfile(spec.file_name_lower));
            assert_eq!(
                find_lockfile_spec(&format!("nested/dir/{}", spec.file_name_lower))
                    .map(|s| s.display_cmd),
                Some(spec.display_cmd)
            );
        }
        assert!(lockfile_advisory("Pipfile.lock", None).contains("pipenv lock"));
        assert!(lockfile_advisory("uv.lock", None).contains("uv lock"));

        assert!(lockfile_advisory("Cargo.lock", None).contains("cargo generate-lockfile"));
        assert!(
            lockfile_advisory("Cargo.lock", Some("cargo check --all-targets"))
                .contains("cargo verification")
        );
        assert!(
            lockfile_advisory("package-lock.json", None)
                .contains("npm install --package-lock-only --ignore-scripts")
        );
        assert!(
            lockfile_advisory("yarn.lock", None).contains("yarn install --mode=update-lockfile")
        );
        assert!(
            lockfile_advisory("bun.lockb", None)
                .contains("bun install --lockfile-only --ignore-scripts")
        );
    }

    #[test]
    fn test_parse_conflict_spans_handles_2way_and_diff3() {
        let lines = [
            "before",
            "<<<<<<< HEAD",
            "let x = 1;",
            "||||||| base",
            "let x = 0;",
            "=======",
            "let x = 2;",
            ">>>>>>> feat",
            "after",
        ];
        let spans = parse_conflict_spans(&lines);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].start_line, 1);
        assert_eq!(spans[0].end_line, 8);
        assert!(spans[0].has_diff3_base);
        assert_eq!(spans[0].ours_label, "HEAD");
        assert_eq!(spans[0].theirs_label, "feat");
        assert_eq!(spans[0].base_lines, vec!["let x = 0;"]);
        assert_eq!(spans[0].ours_lines, vec!["let x = 1;"]);
        assert_eq!(spans[0].theirs_lines, vec!["let x = 2;"]);
    }
}
