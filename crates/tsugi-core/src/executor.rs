//! # Command Executor
//!
//! Executes the resolved Git commands from a [`ResolutionPlan`], one step at a time,
//! reporting progress and requesting confirmations across the [`ExecutionObserver`] seam.

use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use colored::Colorize;
use tracing::{debug, error};

use crate::types::{ExecutionStep, ResolutionPlan, TsugiError};

/// Outcome of a confirmation request for a command step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmationResult {
    /// Proceed with executing the step.
    Proceed,
    /// Skip this step and proceed to subsequent steps.
    Skip,
    /// Abort plan execution immediately.
    Abort,
}

/// Seam separating command execution from presentation and user interaction.
pub trait ExecutionObserver: Send + Sync {
    /// Called when plan execution starts.
    fn on_plan_start(&self, _plan: &ResolutionPlan) {}

    /// Called before executing an individual step.
    fn on_step_start(&self, _step_num: usize, _total: usize, _step: &ExecutionStep) {}

    /// Called when a command step produces output.
    fn on_step_output(&self, _line: &str) {}

    /// Request user confirmation for dangerous or flagged steps.
    fn request_confirmation(&self, _step: &ExecutionStep) -> ConfirmationResult {
        ConfirmationResult::Proceed
    }

    /// Called when a step completes.
    fn on_step_complete(&self, _step_num: usize, _step: &ExecutionStep, _success: bool) {}

    /// Called when the entire plan finishes executing.
    fn on_plan_complete(&self, _plan: &ResolutionPlan, _executed_count: usize) {}
}

/// Terminal observer displaying ANSI-colored steps and reading confirmation from stdin.
#[derive(Debug, Clone)]
pub struct TerminalObserver {
    auto_confirm: bool,
}

impl TerminalObserver {
    pub fn new(auto_confirm: bool) -> Self {
        Self { auto_confirm }
    }
}

impl ExecutionObserver for TerminalObserver {
    fn on_step_start(&self, step_num: usize, total: usize, step: &ExecutionStep) {
        if step.cmd.starts_with('#') {
            println!(
                "\n{} {} {}",
                format!("[{step_num}/{total}]").dimmed(),
                "📝",
                step.explanation.yellow()
            );
        } else {
            println!(
                "\n{} {} {}",
                format!("[{step_num}/{total}]").dimmed(),
                "▶".green().bold(),
                step.cmd.white().bold()
            );
            println!("  {}", step.explanation.dimmed());
        }
    }

    fn on_step_output(&self, line: &str) {
        println!("  {}", line.dimmed());
    }

    fn request_confirmation(&self, step: &ExecutionStep) -> ConfirmationResult {
        if self.auto_confirm || !step.requires_confirmation {
            return ConfirmationResult::Proceed;
        }

        print!(
            "\n  {} ",
            "Execute this command? [y/N/s(kip)]:".yellow().bold()
        );
        io::stdout().flush().ok();

        let mut input = String::new();
        if io::stdin().read_line(&mut input).is_err() {
            return ConfirmationResult::Abort;
        }

        match input.trim().to_lowercase().as_str() {
            "y" | "yes" => ConfirmationResult::Proceed,
            "s" | "skip" => ConfirmationResult::Skip,
            _ => ConfirmationResult::Abort,
        }
    }

    fn on_step_complete(&self, _step_num: usize, step: &ExecutionStep, success: bool) {
        if !step.cmd.starts_with('#') {
            if success {
                println!("  {} Done", "✔".green().bold());
            } else {
                println!("  {} Failed", "✖".red().bold());
            }
        }
    }
}

/// In-memory observer capturing execution events, suitable for automated tests.
#[derive(Debug, Default, Clone)]
pub struct CapturingObserver {
    pub started_steps: Arc<Mutex<Vec<String>>>,
    pub output_lines: Arc<Mutex<Vec<String>>>,
    pub completed_steps: Arc<Mutex<Vec<String>>>,
    auto_confirm: bool,
}

impl CapturingObserver {
    pub fn new(auto_confirm: bool) -> Self {
        Self {
            started_steps: Arc::new(Mutex::new(Vec::new())),
            output_lines: Arc::new(Mutex::new(Vec::new())),
            completed_steps: Arc::new(Mutex::new(Vec::new())),
            auto_confirm,
        }
    }
}

impl ExecutionObserver for CapturingObserver {
    fn on_step_start(&self, _step_num: usize, _total: usize, step: &ExecutionStep) {
        self.started_steps.lock().unwrap().push(step.cmd.clone());
    }

    fn on_step_output(&self, line: &str) {
        self.output_lines.lock().unwrap().push(line.to_string());
    }

    fn request_confirmation(&self, _step: &ExecutionStep) -> ConfirmationResult {
        if self.auto_confirm {
            ConfirmationResult::Proceed
        } else {
            ConfirmationResult::Abort
        }
    }

    fn on_step_complete(&self, _step_num: usize, step: &ExecutionStep, success: bool) {
        if success {
            self.completed_steps.lock().unwrap().push(step.cmd.clone());
        }
    }
}

/// Execute a resolution plan with an observer adapter.
pub fn execute_plan_with_observer(
    plan: &ResolutionPlan,
    repo_path: &Path,
    observer: &dyn ExecutionObserver,
) -> Result<Vec<String>, TsugiError> {
    execute_plan_with_observer_partial(plan, repo_path, observer).map_err(|(_partial, err)| err)
}

/// Execute a resolution plan and return any already-executed commands on mid-plan failure.
pub fn execute_plan_with_observer_partial(
    plan: &ResolutionPlan,
    repo_path: &Path,
    observer: &dyn ExecutionObserver,
) -> Result<Vec<String>, (Vec<String>, TsugiError)> {
    let mut executed_commands = Vec::new();
    let total = plan.execution_steps.len();

    observer.on_plan_start(plan);

    for (i, step) in plan.execution_steps.iter().enumerate() {
        let step_num = i + 1;
        observer.on_step_start(step_num, total, step);

        // Skip comments
        if step.cmd.starts_with('#') {
            continue;
        }

        // Handle confirmation
        if step.requires_confirmation {
            match observer.request_confirmation(step) {
                ConfirmationResult::Proceed => {}
                ConfirmationResult::Skip => {
                    continue;
                }
                ConfirmationResult::Abort => {
                    return Err((
                        executed_commands,
                        TsugiError::ExecutionFailed {
                            cmd: step.cmd.clone(),
                            reason: "Aborted by user".to_string(),
                        },
                    ));
                }
            }
        }

        // Execute command (stream output live to observer with timeout protection)
        match execute_git_command_with_observer(&step.cmd, repo_path, Some(observer)) {
            Ok(_output) => {
                observer.on_step_complete(step_num, step, true);
                executed_commands.push(step.cmd.clone());
            }
            Err(e) => {
                error!("Command failed: {}", step.cmd);
                observer.on_step_complete(step_num, step, false);
                return Err((
                    executed_commands,
                    TsugiError::ExecutionFailed {
                        cmd: step.cmd.clone(),
                        reason: e.to_string(),
                    },
                ));
            }
        }
    }

    observer.on_plan_complete(plan, executed_commands.len());
    Ok(executed_commands)
}

/// Convenience entry point using the interactive TerminalObserver.
pub fn execute_plan(
    plan: &ResolutionPlan,
    repo_path: &Path,
    auto_confirm: bool,
) -> Result<Vec<String>, TsugiError> {
    let observer = TerminalObserver::new(auto_confirm);
    execute_plan_with_observer(plan, repo_path, &observer)
}

const GIT_COMMAND_TIMEOUT_SECS: u64 = 120;

/// Execute a single Git command (or an `&&`-chained sequence of Git commands) and return stdout.
pub fn execute_git_command(cmd: &str, repo_path: &Path) -> Result<String, TsugiError> {
    execute_git_command_with_observer(cmd, repo_path, None)
}

/// Execute a single Git command (or `&&` chain), optionally streaming stdout/stderr live
/// to an [`ExecutionObserver`] and enforcing a non-hanging timeout.
pub fn execute_git_command_with_observer(
    cmd: &str,
    repo_path: &Path,
    observer: Option<&dyn ExecutionObserver>,
) -> Result<String, TsugiError> {
    debug!("Executing: {cmd} in {}", repo_path.display());

    let segments = crate::guardrail::split_git_command_chain(cmd).map_err(|e| {
        TsugiError::ExecutionFailed {
            cmd: cmd.to_string(),
            reason: e.to_string(),
        }
    })?;

    let mut combined_stdout = Vec::new();
    let timeout = Duration::from_secs(GIT_COMMAND_TIMEOUT_SECS);

    for parts in segments {
        let mut child = Command::new(&parts[0])
            .args(&parts[1..])
            .current_dir(repo_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("GIT_EDITOR", "true")
            .env("GIT_SEQUENCE_EDITOR", "true")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never")
            .env("SSH_ASKPASS_REQUIRE", "never")
            .spawn()
            .map_err(|e| TsugiError::ExecutionFailed {
                cmd: cmd.to_string(),
                reason: format!("Failed to spawn process: {e}"),
            })?;

        let (tx, rx) = mpsc::channel::<(bool, String)>();
        let stdout_handle = child.stdout.take().map(|out| {
            let tx_out = tx.clone();
            std::thread::spawn(move || pump_stream(out, false, tx_out))
        });
        let stderr_handle = child.stderr.take().map(|err| {
            let tx_err = tx.clone();
            std::thread::spawn(move || pump_stream(err, true, tx_err))
        });
        drop(tx);

        let started = Instant::now();
        let mut stdout_lines = Vec::new();
        let mut stderr_lines = Vec::new();
        let mut status_opt = None;

        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok((is_stderr, line)) => {
                    if is_stderr {
                        stderr_lines.push(line.clone());
                    } else {
                        stdout_lines.push(line.clone());
                    }
                    if let Some(obs) = observer {
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            obs.on_step_output(trimmed);
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    if status_opt.is_none() {
                        status_opt = child.wait().ok();
                    }
                    break;
                }
            }

            if status_opt.is_none() {
                if let Ok(Some(st)) = child.try_wait() {
                    status_opt = Some(st);
                }
            }

            if status_opt.is_none() && started.elapsed() >= timeout {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(h) = stdout_handle {
                    let _ = h.join();
                }
                if let Some(h) = stderr_handle {
                    let _ = h.join();
                }
                return Err(TsugiError::ExecutionFailed {
                    cmd: cmd.to_string(),
                    reason: format!(
                        "Timed out after {}s (check network, SSH passphrase, or credential helper)",
                        timeout.as_secs()
                    ),
                });
            }
        }

        if let Some(h) = stdout_handle {
            let _ = h.join();
        }
        if let Some(h) = stderr_handle {
            let _ = h.join();
        }

        let status = status_opt.ok_or_else(|| TsugiError::ExecutionFailed {
            cmd: cmd.to_string(),
            reason: "Failed to collect git process exit status".to_string(),
        })?;

        let stdout = stdout_lines.join("\n");
        let stderr = stderr_lines.join("\n");

        if !status.success() {
            let error_msg = if !stderr.trim().is_empty() {
                stderr.trim().to_string()
            } else if !stdout.trim().is_empty() {
                stdout.trim().to_string()
            } else {
                format!("Exit code: {status}")
            };

            return Err(TsugiError::ExecutionFailed {
                cmd: cmd.to_string(),
                reason: error_msg,
            });
        }

        if !stderr.trim().is_empty() {
            debug!("stderr (non-fatal): {}", stderr.trim());
        }

        if !stdout.is_empty() {
            combined_stdout.push(stdout);
        }
    }

    Ok(combined_stdout.join("\n"))
}

fn pump_stream<R: Read>(reader: R, is_stderr: bool, tx: mpsc::Sender<(bool, String)>) {
    let mut buf_reader = BufReader::new(reader);
    let mut byte_buf = Vec::new();
    let mut chunk = [0u8; 512];

    loop {
        match buf_reader.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                for &b in &chunk[..n] {
                    if b == b'\n' || b == b'\r' {
                        let line = String::from_utf8_lossy(&byte_buf).to_string();
                        byte_buf.clear();
                        if !line.trim().is_empty() && tx.send((is_stderr, line)).is_err() {
                            return;
                        }
                    } else {
                        byte_buf.push(b);
                    }
                }
            }
        }
    }

    if !byte_buf.is_empty() {
        let line = String::from_utf8_lossy(&byte_buf).to_string();
        if !line.trim().is_empty() {
            let _ = tx.send((is_stderr, line));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{PlanSource, RiskTier};
    use tempfile::TempDir;

    #[test]
    fn test_capturing_observer_executes_steps() {
        let tmp = TempDir::new().unwrap();
        // Initialize git repo so git status works
        let _repo = git2::Repository::init(tmp.path()).unwrap();

        let plan = ResolutionPlan {
            root_cause: "Test plan".to_string(),
            risk_tier: RiskTier::ReadOnly,
            execution_steps: vec![
                ExecutionStep {
                    cmd: "git status".to_string(),
                    explanation: "Check git status".to_string(),
                    requires_confirmation: false,
                },
                ExecutionStep {
                    cmd: "# comment step".to_string(),
                    explanation: "Documentation".to_string(),
                    requires_confirmation: false,
                },
            ],
            rollback_cmd: "none".to_string(),
            source: PlanSource::Tier0,
            confidence: 1.0,
        };

        let observer = CapturingObserver::new(true);
        let executed = execute_plan_with_observer(&plan, tmp.path(), &observer).unwrap();

        assert_eq!(executed.len(), 1);
        assert_eq!(executed[0], "git status");
        assert_eq!(observer.started_steps.lock().unwrap().len(), 2);
        assert_eq!(observer.completed_steps.lock().unwrap().len(), 1);
    }

    #[test]
    fn test_capturing_observer_confirmation_abort() {
        let tmp = TempDir::new().unwrap();
        let plan = ResolutionPlan {
            root_cause: "Dangerous plan".to_string(),
            risk_tier: RiskTier::MutatingDangerous,
            execution_steps: vec![ExecutionStep {
                cmd: "git reset --hard".to_string(),
                explanation: "Hard reset".to_string(),
                requires_confirmation: true,
            }],
            rollback_cmd: "none".to_string(),
            source: PlanSource::Tier0,
            confidence: 1.0,
        };

        // auto_confirm = false -> should abort
        let observer = CapturingObserver::new(false);
        let result = execute_plan_with_observer(&plan, tmp.path(), &observer);
        assert!(result.is_err());
    }

    #[test]
    fn test_execute_git_command_rejects_non_git() {
        let tmp = TempDir::new().unwrap();
        let plan = ResolutionPlan {
            root_cause: "Malicious plan".to_string(),
            risk_tier: RiskTier::MutatingDangerous,
            execution_steps: vec![ExecutionStep {
                cmd: "rm -rf /".to_string(),
                explanation: "Delete files".to_string(),
                requires_confirmation: false,
            }],
            rollback_cmd: "none".to_string(),
            source: PlanSource::Tier0,
            confidence: 1.0,
        };

        let observer = CapturingObserver::new(true);
        let result = execute_plan_with_observer(&plan, tmp.path(), &observer);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("non-git"));
    }

    #[test]
    fn test_execute_git_command_handles_quoted_arguments() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();

        // Create an initial commit
        let test_file = tmp.path().join("dummy.txt");
        std::fs::write(&test_file, "initial").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("dummy.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Initial commit", &tree, &[]).unwrap();

        // Modify file to stash
        std::fs::write(&test_file, "modified content").unwrap();

        let plan = ResolutionPlan {
            root_cause: "Stash test".to_string(),
            risk_tier: RiskTier::MutatingSafe,
            execution_steps: vec![ExecutionStep {
                cmd: "git stash push -m \"tsugi safety backup message\"".to_string(),
                explanation: "Stash with spaces in quotes".to_string(),
                requires_confirmation: false,
            }],
            rollback_cmd: "git stash pop".to_string(),
            source: PlanSource::Tier0,
            confidence: 1.0,
        };

        let observer = CapturingObserver::new(true);
        let executed = execute_plan_with_observer(&plan, tmp.path(), &observer).unwrap();
        assert_eq!(executed.len(), 1);
    }

    #[test]
    fn test_editor_and_terminal_prompt_env_vars_prevent_hang() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();
        let tree_id = repo.index().unwrap().write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Initial commit", &tree, &[]).unwrap();

        // Executing git commit without message should fail immediately via GIT_EDITOR=true rather than hanging
        let res = execute_git_command("git commit --allow-empty", tmp.path());
        assert!(res.is_err(), "git commit without message should fail rather than hang on interactive editor");
    }

    #[test]
    fn test_execute_git_command_runs_chained_commands() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        let test_file = tmp.path().join("chain.txt");
        std::fs::write(&test_file, "v1\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("chain.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Initial", &tree, &[]).unwrap();

        let out = execute_git_command("git branch feat-chain && git switch feat-chain", tmp.path())
            .expect("chained git commands should execute cleanly without shell");
        let _ = out;
        assert_eq!(repo.head().unwrap().shorthand().unwrap(), "feat-chain");
    }

    #[test]
    fn test_execute_git_command_with_observer_streams_output() {
        let tmp = TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        let test_file = tmp.path().join("stream.txt");
        std::fs::write(&test_file, "hello\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("stream.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Initial", &tree, &[]).unwrap();

        let observer = CapturingObserver::new(true);
        let out = execute_git_command_with_observer("git log --oneline -n 1", tmp.path(), Some(&observer))
            .expect("streaming log command should succeed");
        assert!(out.contains("Initial"));
        let captured = observer.output_lines.lock().unwrap();
        assert!(captured.iter().any(|l| l.contains("Initial")));
    }
}
