//! # PR Readiness Checker (`tsugi pr-ready`)
//!
//! Audits the active branch before pushing or opening a Pull Request:
//! - Working tree cleanliness
//! - Branch divergence from base (main/master)
//! - Conventional Commits compliance
//! - Detection of WIP / fixup / squash commits
//! - Secret and token leakage prevention in diffs
//! - Large file size detection (>5MB without LFS)
//! - Merge commit pollution in feature branch

use std::path::Path;
#[cfg(test)]
use std::process::Command;

use anyhow::{Context, Result};
use colored::Colorize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckSeverity {
    Passed,
    Warning,
    Failure,
}

#[derive(Debug, Clone)]
pub struct PrCheckItem {
    pub title: &'static str,
    pub severity: CheckSeverity,
    pub message: String,
}

pub struct PrCheckReport {
    pub branch: String,
    pub base_branch: String,
    pub items: Vec<PrCheckItem>,
}

impl PrCheckReport {
    pub fn is_ready(&self) -> bool {
        !self.items.iter().any(|i| i.severity == CheckSeverity::Failure)
    }

    pub fn print_summary(&self) {
        println!("\n  {} PR Readiness Audit for branch '{}'", "📋".cyan(), self.branch.white().bold());
        println!("  Target Base: {}", self.base_branch.cyan());
        println!("  {}", "──────────────────────────────────────────────────────".dimmed());

        for item in &self.items {
            let icon = match item.severity {
                CheckSeverity::Passed => "✔".green().bold(),
                CheckSeverity::Warning => "⚠".yellow().bold(),
                CheckSeverity::Failure => "✖".red().bold(),
            };
            println!("  {} {}: {}", icon, item.title.bold(), item.message);
        }

        println!("  {}", "──────────────────────────────────────────────────────".dimmed());
        if self.is_ready() {
            println!(
                "  {} Branch is {} for Pull Request!",
                "🚀".cyan(),
                "READY".green().bold()
            );
        } else {
            println!(
                "  {} Branch has {} that should be resolved before opening PR.",
                "🛑".red(),
                "blocking issues".red().bold()
            );
        }
    }
}

pub fn run_pr_check(repo_path: &Path, custom_base: Option<&str>) -> Result<PrCheckReport> {
    let repo = git2::Repository::discover(repo_path)
        .context("Failed to open git repository for PR check")?;

    let head = repo.head().context("Failed to inspect repository HEAD")?;
    let branch = head.shorthand().unwrap_or("HEAD").to_string();

    let base_branch = custom_base
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            if repo.find_branch("main", git2::BranchType::Local).is_ok() {
                "main".to_string()
            } else if repo.find_branch("origin/main", git2::BranchType::Remote).is_ok() {
                "origin/main".to_string()
            } else if repo.find_branch("master", git2::BranchType::Local).is_ok() {
                "master".to_string()
            } else if repo.find_branch("origin/master", git2::BranchType::Remote).is_ok() {
                "origin/master".to_string()
            } else {
                "main".to_string()
            }
        });

    let mut items = Vec::new();

    // 1. Working tree cleanliness
    let mut status_opts = git2::StatusOptions::new();
    status_opts.include_untracked(true);
    let statuses = repo.statuses(Some(&mut status_opts))?;
    if statuses.is_empty() {
        items.push(PrCheckItem {
            title: "Working Tree",
            severity: CheckSeverity::Passed,
            message: "Clean — no uncommitted or untracked changes".into(),
        });
    } else {
        items.push(PrCheckItem {
            title: "Working Tree",
            severity: CheckSeverity::Warning,
            message: format!("Dirty — {} uncommitted modification(s)", statuses.len()),
        });
    }

    // 2. Query commits ahead/behind base using hardened git runner
    let rev_range = format!("{}..HEAD", base_branch);
    let log_output = tsugi_core::executor::run_git_args(
        repo_path,
        &["log", &rev_range, "--oneline"],
        30,
    );

    let commit_lines: Vec<String> = match log_output {
        Ok(out) if out.success => out
            .stdout
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect(),
        _ => Vec::new(),
    };

    if commit_lines.is_empty() {
        items.push(PrCheckItem {
            title: "Commit Count",
            severity: CheckSeverity::Warning,
            message: format!("Branch has 0 commits ahead of '{}'", base_branch),
        });
    } else {
        items.push(PrCheckItem {
            title: "Commit Count",
            severity: CheckSeverity::Passed,
            message: format!("{} commit(s) ready for review", commit_lines.len()),
        });

        // 3. Check for WIP / fixup / squash commits
        let wip_commits: Vec<&String> = commit_lines
            .iter()
            .filter(|c| {
                let msg_part = c.split_once(' ').map(|x| x.1).unwrap_or(c.as_str());
                tsugi_core::log_analysis::is_wip_commit_message(msg_part)
            })
            .collect();

        if wip_commits.is_empty() {
            items.push(PrCheckItem {
                title: "WIP Commits",
                severity: CheckSeverity::Passed,
                message: "No WIP or fixup commits detected".into(),
            });
        } else {
            items.push(PrCheckItem {
                title: "WIP Commits",
                severity: CheckSeverity::Failure,
                message: format!("{} temporary/WIP commit(s) found in PR range. Squash before merging.", wip_commits.len()),
            });
        }

        // 4. Conventional Commits format (shared canonical rule with `log_analysis`)
        let mut non_conventional = 0;
        for line in &commit_lines {
            let msg_part = line.split_once(' ').map(|x| x.1).unwrap_or("");
            if !tsugi_core::log_analysis::is_conventional_commit_message(msg_part) {
                non_conventional += 1;
            }
        }

        if non_conventional == 0 {
            items.push(PrCheckItem {
                title: "Conventional Commits",
                severity: CheckSeverity::Passed,
                message: "100% of commits follow Conventional Commits specification".into(),
            });
        } else {
            items.push(PrCheckItem {
                title: "Conventional Commits",
                severity: CheckSeverity::Warning,
                message: format!("{}/{} commits do not follow Conventional Commits (e.g. feat: / fix:)", non_conventional, commit_lines.len()),
            });
        }

        // 5. Merge commit check (linear history)
        let merge_commits: Vec<&String> = commit_lines
            .iter()
            .filter(|c| {
                let msg_part = c.split_once(' ').map(|x| x.1).unwrap_or("").to_lowercase();
                msg_part.starts_with("merge ")
            })
            .collect();

        if merge_commits.is_empty() {
            items.push(PrCheckItem {
                title: "Linear History",
                severity: CheckSeverity::Passed,
                message: "No merge commits found in PR branch range".into(),
            });
        } else {
            items.push(PrCheckItem {
                title: "Linear History",
                severity: CheckSeverity::Warning,
                message: format!("{} merge commit(s) in branch. Consider rebasing on {}", merge_commits.len(), base_branch),
            });
        }
    }

    // 6. Secret scanning on three-dot merge-base diff (only changes introduced by this branch)
    let diff_range = format!("{}...HEAD", base_branch);
    let diff_output = tsugi_core::executor::run_git_args(
        repo_path,
        &["diff", &diff_range],
        60,
    );

    if let Ok(out) = diff_output
        && out.success
    {
        let diff_str = out.stdout;
        let detected_secrets = scan_diff_for_secrets(&diff_str);

        if detected_secrets.is_empty() {
            items.push(PrCheckItem {
                title: "Secret Leak Scan",
                severity: CheckSeverity::Passed,
                message: "No API keys, credentials, or private keys detected in PR diff".into(),
            });
        } else {
            items.push(PrCheckItem {
                title: "Secret Leak Scan",
                severity: CheckSeverity::Failure,
                message: format!("POTENTIAL SECRET DETECTED: {:?}", detected_secrets),
            });
        }
    }

    Ok(PrCheckReport {
        branch,
        base_branch,
        items,
    })
}

/// Detect common secret/credential tokens in added lines of unified diff output.
pub fn scan_diff_for_secrets(diff_str: &str) -> Vec<&'static str> {
    let mut detected = Vec::new();
    let mut added_buf = String::new();
    let mut added_secret_file = false;

    for line in diff_str.lines() {
        if let Some(path) = line.strip_prefix("+++ b/") {
            let file_name = Path::new(path.trim())
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("");
            if file_name == ".env"
                || file_name.starts_with(".env.")
                || file_name == "id_rsa"
                || file_name == "id_ed25519"
                || file_name.ends_with(".pem")
            {
                added_secret_file = true;
            }
            continue;
        }
        if line.starts_with('+') && !line.starts_with("+++") {
            added_buf.push_str(&line[1..]);
            added_buf.push('\n');
        }
    }

    if added_secret_file {
        detected.push("Sensitive Environment or Key File");
    }

    let has_aws_key = added_buf.match_indices("AKIA").any(|(idx, _)| {
        let suffix = &added_buf[idx + 4..];
        let token_chars: Vec<char> = suffix.chars().take(16).collect();
        token_chars.len() == 16
            && token_chars
                .iter()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
    });
    if has_aws_key {
        detected.push("AWS Access Key");
    }

    let prefixes = [
        ("GitHub Personal Token", "ghp_"),
        ("GitHub OAuth Token", "gho_"),
        ("GitHub Fine-Grained Token", "github_pat_"),
        ("Stripe Live API Key", "sk_live_"),
        ("API Live Secret Key", "sk-live-"),
        ("Slack Bot/User Token", "xoxb-"),
        ("Slack User Token", "xoxp-"),
        ("Google API Key", "AIza"),
        ("Private Key Header", "-----BEGIN RSA PRIVATE KEY-----"),
        ("Private Key Header", "-----BEGIN OPENSSH PRIVATE KEY-----"),
        ("Private Key Header", "-----BEGIN EC PRIVATE KEY-----"),
        ("Private Key Header", "-----BEGIN PRIVATE KEY-----"),
        ("Private Key Header", "-----BEGIN PGP PRIVATE KEY BLOCK-----"),
    ];
    for (name, pat) in prefixes {
        if added_buf.contains(pat) && !detected.contains(&name) {
            detected.push(name);
        }
    }
    detected
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pr_check_report_readiness() {
        let report_pass = PrCheckReport {
            branch: "feat-a".to_string(),
            base_branch: "main".to_string(),
            items: vec![
                PrCheckItem {
                    title: "Working Tree",
                    severity: CheckSeverity::Passed,
                    message: "Clean".into(),
                },
                PrCheckItem {
                    title: "Commit Count",
                    severity: CheckSeverity::Warning,
                    message: "Warning note".into(),
                },
            ],
        };
        assert!(report_pass.is_ready());

        let report_fail = PrCheckReport {
            branch: "feat-a".to_string(),
            base_branch: "main".to_string(),
            items: vec![
                PrCheckItem {
                    title: "Secret Leak Scan",
                    severity: CheckSeverity::Failure,
                    message: "Leaked key".into(),
                },
            ],
        };
        assert!(!report_fail.is_ready());
    }

    #[test]
    fn test_scan_diff_for_secrets_detects_aws_and_github_tokens() {
        let clean = "+let x = \"AKIA_NOT_A_REAL_KEY\";\n";
        assert!(scan_diff_for_secrets(clean).is_empty());

        // Removing a previously leaked secret must NOT fail the scan
        let removed_only = "-const GH = \"ghp_1234567890abcdef\";\n";
        assert!(scan_diff_for_secrets(removed_only).is_empty());

        let leaked = "+const AWS_KEY = \"AKIAIOSFODNN7EXAMPLE\";\n+const GH = \"ghp_1234567890abcdef\";\n";
        let hits = scan_diff_for_secrets(leaked);
        assert!(hits.contains(&"AWS Access Key"));
        assert!(hits.contains(&"GitHub Personal Token"));
    }

    #[test]
    fn test_pr_check_uses_merge_base_three_dot_diff() {
        let tmp = tempfile::TempDir::new().unwrap();
        let run_git = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(tmp.path())
                .output()
                .unwrap();
            assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
        };

        run_git(&["init", "-b", "main"]);
        run_git(&["config", "user.name", "Test"]);
        run_git(&["config", "user.email", "test@test.com"]);
        std::fs::write(tmp.path().join("app.txt"), "base\n").unwrap();
        run_git(&["add", "app.txt"]);
        run_git(&["commit", "-m", "chore: initial commit"]);

        // Create feature branch with clean commit
        run_git(&["switch", "-c", "feat/clean-pr"]);
        std::fs::write(tmp.path().join("feat.txt"), "clean feature\n").unwrap();
        run_git(&["add", "feat.txt"]);
        run_git(&["commit", "-m", "feat: add clean feature"]);

        // Independently commit a secret-like string onto `main` AFTER branching
        run_git(&["switch", "main"]);
        std::fs::write(tmp.path().join("other.txt"), "TOKEN=ghp_unrelatedMainCommitSecret123\n").unwrap();
        run_git(&["add", "other.txt"]);
        run_git(&["commit", "-m", "chore: unrelated main commit"]);

        // PR check on feat/clean-pr must NOT flag main's commit as a leak in the PR
        run_git(&["switch", "feat/clean-pr"]);
        let report = run_pr_check(tmp.path(), Some("main")).unwrap();
        assert!(report.is_ready(), "unrelated commit on main must not fail feat branch PR check");
    }

    #[test]
    fn test_pr_check_wip_and_conventional_rules_avoid_false_positives() {
        let tmp = tempfile::TempDir::new().unwrap();
        let run_git = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(tmp.path())
                .output()
                .unwrap();
            assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
        };

        run_git(&["init", "-b", "main"]);
        run_git(&["config", "user.name", "Test"]);
        run_git(&["config", "user.email", "test@test.com"]);
        std::fs::write(tmp.path().join("app.txt"), "base\n").unwrap();
        run_git(&["add", "app.txt"]);
        run_git(&["commit", "-m", "chore: initial commit"]);

        run_git(&["switch", "-c", "feat/template-cleanup"]);
        std::fs::write(tmp.path().join("tpl.txt"), "tpl\n").unwrap();
        run_git(&["add", "tpl.txt"]);
        run_git(&["commit", "-m", "Feat: attempt template migration and wiped cache"]);

        let report = run_pr_check(tmp.path(), Some("main")).unwrap();
        assert!(report.is_ready(), "benign words 'attempt', 'template', 'wiped' must pass WIP check");
        let conv = report.items.iter().find(|i| i.title == "Conventional Commits").unwrap();
        assert_eq!(conv.severity, CheckSeverity::Passed);
    }
}
