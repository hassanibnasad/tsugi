//! # Git Lost Commit & State Recovery (`tsugi recover`)
//!
//! Hunts for accidentally lost, detached, or reset commits using a combination
//! of `git reflog` archaeology and `git fsck --unreachable`.

use std::path::Path;

use anyhow::Result;
use colored::Colorize;

#[derive(Debug, Clone)]
pub struct LostCommit {
    pub sha_short: String,
    #[allow(dead_code)]
    pub sha_full: String,
    pub message: String,
    pub author: String,
    pub date: String,
    pub source: &'static str,
}

/// Locate dangling or abandoned commits in the repository.
pub fn find_lost_commits(repo_path: &Path, limit: usize) -> Result<Vec<LostCommit>> {
    let mut commits = Vec::new();
    let mut seen_shas = std::collections::HashSet::new();

    // 1. Reflog archaeology: examine commits in reflog that are no longer HEAD or branches
    let reflog_out = tsugi_core::executor::run_git_args(
        repo_path,
        &["reflog", "-n", "60", "--pretty=format:%h|%H|%an|%cr|%s"],
        30,
    );

    if let Ok(out) = reflog_out
        && out.success
    {
        for line in out.stdout.lines() {
            let parts: Vec<&str> = line.split('|').collect();
            if parts.len() >= 5 {
                let sha_short = parts[0].to_string();
                let sha_full = parts[1].to_string();
                let author = parts[2].to_string();
                let date = parts[3].to_string();
                let message = parts[4..].join("|");

                if seen_shas.insert(sha_short.clone()) {
                    commits.push(LostCommit {
                        sha_short,
                        sha_full,
                        message,
                        author,
                        date,
                        source: "reflog",
                    });
                }
            }
        }
    }

    // 2. Fsck unreachable search (batched metadata query instead of N+1 git log subprocesses)
    let fsck_out = tsugi_core::executor::run_git_args(
        repo_path,
        &["fsck", "--unreachable", "--no-reflogs"],
        60,
    );

    if let Ok(out) = fsck_out
        && out.success
    {
        let mut unreachable_oids = Vec::new();
        for line in out.stdout.lines() {
            if let Some(rest) = line.strip_prefix("unreachable commit ") {
                let sha = rest.trim();
                let sha_short = if sha.len() >= 7 { &sha[..7] } else { sha };
                if seen_shas.insert(sha_short.to_string()) {
                    unreachable_oids.push(sha.to_string());
                }
            }
        }

        let remaining = limit.saturating_sub(commits.len());
        if remaining > 0 && !unreachable_oids.is_empty() {
            unreachable_oids.truncate(remaining);
            let mut log_args = vec![
                "log".to_string(),
                "--no-walk".to_string(),
                "--pretty=format:%h|%H|%an|%cr|%s".to_string(),
            ];
            log_args.extend(unreachable_oids);
            let arg_refs: Vec<&str> = log_args.iter().map(String::as_str).collect();
            if let Ok(log_out) = tsugi_core::executor::run_git_args(repo_path, &arg_refs, 30)
                && log_out.success
            {
                for line in log_out.stdout.lines() {
                    let p: Vec<&str> = line.split('|').collect();
                    if p.len() >= 5 {
                        commits.push(LostCommit {
                            sha_short: p[0].to_string(),
                            sha_full: p[1].to_string(),
                            author: p[2].to_string(),
                            date: p[3].to_string(),
                            message: p[4..].join("|"),
                            source: "dangling object",
                        });
                    }
                }
            }
        }
    }

    commits.truncate(limit);
    Ok(commits)
}

/// Print formatted list of lost commits with recovery commands.
pub fn print_recovery_list(commits: &[LostCommit]) {
    if commits.is_empty() {
        println!("\n  {} No lost or dangling commits found. Repository graph is intact.", "✔".green().bold());
        return;
    }

    println!("\n  {} Found {} recoverable commit candidate(s):", "🔍".cyan(), commits.len().to_string().cyan().bold());
    println!("  {}", "─────────────────────────────────────────────────────────────".dimmed());

    for (idx, c) in commits.iter().enumerate() {
        println!(
            "  [{}] {} ({}) — {}",
            (idx + 1).to_string().cyan().bold(),
            c.sha_short.yellow().bold(),
            c.date.dimmed(),
            c.message.white().bold()
        );
        println!(
            "      Author: {} | Source: {}",
            c.author.dimmed(),
            c.source.cyan()
        );
        println!(
            "      Recover: {}",
            format!("git switch -c recovery/{} {}", c.sha_short, c.sha_short).green()
        );
        println!();
    }

    println!("  {} Run the green command above to resurrect any commit into a branch.", "💡".cyan());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_print_empty_recovery_list_does_not_panic() {
        print_recovery_list(&[]);
    }

    #[test]
    fn test_print_recovery_list_items() {
        let items = vec![LostCommit {
            sha_short: "abc1234".to_string(),
            sha_full: "abc1234567890abcdef".to_string(),
            message: "lost test commit".to_string(),
            author: "Tester".to_string(),
            date: "1 hour ago".to_string(),
            source: "reflog",
        }];
        print_recovery_list(&items);
    }
}
