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
                "\n{} 📝 {}",
                format!("[{step_num}/{total}]").dimmed(),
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

/// Structured outcome from running a bounded Git subprocess.
#[derive(Debug, Clone)]
pub struct GitCommandOutput {
    pub success: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// Policy controlling how `&&`-chained command strings are split into segments.
#[derive(Debug, Clone, Copy)]
pub struct ChainSplitPolicy {
    pub forbid_shell_ops: bool,
    pub allow_literal_backslash: bool,
}

/// Split a command string on unquoted `&&` into trimmed segment strings.
pub fn split_chain_segments(cmd: &str, policy: ChainSplitPolicy) -> Result<Vec<String>, TsugiError> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return Err(if policy.forbid_shell_ops {
            TsugiError::PolicyViolation("Empty command step encountered".to_string())
        } else {
            TsugiError::ExecutionFailed {
                cmd: cmd.to_string(),
                reason: "Empty verification command".to_string(),
            }
        });
    }

    let mut segments = Vec::new();
    let mut current = String::new();
    let mut chars = trimmed.chars().peekable();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    while let Some(c) = chars.next() {
        if escaped {
            current.push(c);
            escaped = false;
            continue;
        }

        if policy.allow_literal_backslash {
            if c == '\\' && in_double && chars.peek() == Some(&'"') {
                current.push(c);
                if let Some(next_q) = chars.next() {
                    current.push(next_q);
                }
                continue;
            }
        } else if c == '\\' && !in_single {
            current.push(c);
            escaped = true;
            continue;
        }

        if c == '\'' && !in_double {
            in_single = !in_single;
            current.push(c);
            continue;
        }

        if c == '"' && !in_single {
            in_double = !in_double;
            current.push(c);
            continue;
        }

        if policy.forbid_shell_ops
            && !in_single
            && (c == '`' || (c == '$' && chars.peek() == Some(&'(')))
        {
            return Err(TsugiError::PolicyViolation(format!(
                "Command '{}' contains forbidden shell substitution syntax",
                cmd
            )));
        }

        if !in_single && !in_double {
            if policy.forbid_shell_ops && matches!(c, ';' | '|' | '\n' | '\r' | '>' | '<') {
                return Err(TsugiError::PolicyViolation(format!(
                    "Command '{}' contains forbidden shell operator '{}'",
                    cmd, c
                )));
            }
            if c == '&' {
                if chars.peek() == Some(&'&') {
                    chars.next();
                    let seg = current.trim().to_string();
                    if seg.is_empty() && !policy.forbid_shell_ops {
                        return Err(TsugiError::ExecutionFailed {
                            cmd: cmd.to_string(),
                            reason: "Invalid '&&' with empty command segment".to_string(),
                        });
                    }
                    segments.push(seg);
                    current.clear();
                    continue;
                } else if policy.forbid_shell_ops {
                    return Err(TsugiError::PolicyViolation(format!(
                        "Command '{}' contains unsupported background operator '&'",
                        cmd
                    )));
                }
            }
        }

        current.push(c);
    }

    if !policy.forbid_shell_ops && (in_single || in_double) {
        return Err(TsugiError::ExecutionFailed {
            cmd: cmd.to_string(),
            reason: "Unclosed quote in verification command".to_string(),
        });
    }

    if !current.trim().is_empty() {
        segments.push(current.trim().to_string());
    } else if !segments.is_empty() {
        return Err(if policy.forbid_shell_ops {
            TsugiError::PolicyViolation(format!(
                "Command '{}' has trailing '&&' with no following git command",
                cmd
            ))
        } else {
            TsugiError::ExecutionFailed {
                cmd: cmd.to_string(),
                reason: "Trailing '&&' in verification command".to_string(),
            }
        });
    }

    Ok(segments)
}

/// Execution specification for the unified bounded subprocess runner.
pub(crate) struct ProcessSpec<'a> {
    pub program: &'a str,
    pub args: &'a [String],
    pub cwd: &'a Path,
    pub timeout: Duration,
    pub env: &'a [(&'a str, &'a str)],
    pub non_interactive_git: bool,
    pub max_stdout_bytes: Option<usize>,
    pub max_stderr_bytes: Option<usize>,
    pub windows_cmd_fallback: bool,
    pub stdin_bytes: Option<&'a [u8]>,
}

pub(crate) enum CaptureMode<'a> {
    /// Split on `\n`/`\r`, trim/skip empty lines, emit live to observer.
    ObservedLines(Option<&'a dyn ExecutionObserver>),
    /// Preserve raw chunk bytes up to optional byte caps (drains pipes to avoid deadlocks).
    RawBytes,
}

pub(crate) struct RawProcessOutput {
    pub status: Option<std::process::ExitStatus>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
}

/// Normalize Windows wrapper scripts (`.cmd` / `.bat`) with fallback to the bare name.
pub(crate) fn normalize_windows_program_candidates(prog: &str) -> Vec<String> {
    if !cfg!(windows) {
        return vec![prog.to_string()];
    }
    match prog.to_ascii_lowercase().as_str() {
        "npm" => vec!["npm.cmd".to_string(), "npm".to_string()],
        "pnpm" => vec!["pnpm.cmd".to_string(), "pnpm".to_string()],
        "yarn" => vec!["yarn.cmd".to_string(), "yarn".to_string()],
        "npx" => vec!["npx.cmd".to_string(), "npx".to_string()],
        "bundle" => vec![
            "bundle.cmd".to_string(),
            "bundle.bat".to_string(),
            "bundle".to_string(),
        ],
        _ => vec![prog.to_string()],
    }
}

pub(crate) fn apply_non_interactive_git_env(cmd: &mut Command) {
    cmd.env("GIT_EDITOR", "true")
        .env("GIT_SEQUENCE_EDITOR", "true")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env("SSH_ASKPASS_REQUIRE", "never");
}

/// Spawn a subprocess with bounded wall-clock timeout, optional stdin payload,
/// dual pipe pump threads, and either live line-observer streaming or raw byte capture.
pub(crate) fn run_process(
    spec: &ProcessSpec<'_>,
    mode: CaptureMode<'_>,
) -> Result<RawProcessOutput, TsugiError> {
    let candidates = if spec.windows_cmd_fallback {
        normalize_windows_program_candidates(spec.program)
    } else {
        vec![spec.program.to_string()]
    };

    let mut spawned = None;
    let mut last_not_found = String::new();
    let display_cmd = if spec.args.is_empty() {
        spec.program.to_string()
    } else {
        format!("{} {}", spec.program, spec.args.join(" "))
    };

    for cand in candidates {
        let mut command = Command::new(&cand);
        command
            .args(spec.args)
            .current_dir(spec.cwd)
            .stdin(if spec.stdin_bytes.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        if spec.non_interactive_git {
            apply_non_interactive_git_env(&mut command);
        }
        for &(k, v) in spec.env {
            command.env(k, v);
        }

        match command.spawn() {
            Ok(c) => {
                spawned = Some(c);
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound && spec.windows_cmd_fallback => {
                last_not_found = format!("{cand}: {e}");
            }
            Err(e) => {
                return Err(TsugiError::ExecutionFailed {
                    cmd: display_cmd,
                    reason: format!("Failed to spawn process '{}': {e}", cand),
                });
            }
        }
    }

    let mut child = spawned.ok_or_else(|| TsugiError::ExecutionFailed {
        cmd: display_cmd.clone(),
        reason: if last_not_found.is_empty() {
            format!("tool '{}' not found", spec.program)
        } else {
            format!("tool '{}' not found ({last_not_found})", spec.program)
        },
    })?;

    let is_line_mode = matches!(mode, CaptureMode::ObservedLines(_));
    let observer = match mode {
        CaptureMode::ObservedLines(obs) => obs,
        CaptureMode::RawBytes => None,
    };

    let (tx, rx) = mpsc::channel::<(bool, Vec<u8>)>();
    let stdout_handle = child.stdout.take().map(|out| {
        let tx_out = tx.clone();
        std::thread::spawn(move || {
            if is_line_mode {
                pump_lines(out, false, tx_out);
            } else {
                pump_raw_bytes(out, false, tx_out);
            }
        })
    });
    let stderr_handle = child.stderr.take().map(|err| {
        let tx_err = tx.clone();
        std::thread::spawn(move || {
            if is_line_mode {
                pump_lines(err, true, tx_err);
            } else {
                pump_raw_bytes(err, true, tx_err);
            }
        })
    });
    drop(tx);

    // Write stdin on a dedicated thread so large payloads cannot deadlock with full stdout/stderr pipes.
    let stdin_handle = if let Some(bytes) = spec.stdin_bytes {
        let owned = bytes.to_vec();
        child.stdin.take().map(|mut stdin| {
            std::thread::spawn(move || {
                let _ = stdin.write_all(&owned);
            })
        })
    } else {
        None
    };

    let started = Instant::now();
    let mut stdout_buf: Vec<u8> = Vec::new();
    let mut stderr_buf: Vec<u8> = Vec::new();
    let mut stdout_lines: Vec<String> = Vec::new();
    let mut stderr_lines: Vec<String> = Vec::new();
    let mut status_opt = None;
    let mut timed_out = false;

    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok((is_stderr, chunk)) => {
                if is_line_mode {
                    let line = String::from_utf8_lossy(&chunk).into_owned();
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
                } else if is_stderr {
                    append_capped(&mut stderr_buf, &chunk, spec.max_stderr_bytes);
                } else {
                    append_capped(&mut stdout_buf, &chunk, spec.max_stdout_bytes);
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

        if status_opt.is_none()
            && let Ok(Some(st)) = child.try_wait()
        {
            status_opt = Some(st);
        }

        if status_opt.is_none() && started.elapsed() >= spec.timeout {
            timed_out = true;
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
    }

    if let Some(h) = stdin_handle {
        let _ = h.join();
    }
    if let Some(h) = stdout_handle {
        let _ = h.join();
    }
    if let Some(h) = stderr_handle {
        let _ = h.join();
    }

    if is_line_mode {
        stdout_buf = stdout_lines.join("\n").into_bytes();
        stderr_buf = stderr_lines.join("\n").into_bytes();
    }

    Ok(RawProcessOutput {
        status: status_opt,
        stdout: stdout_buf,
        stderr: stderr_buf,
        timed_out,
    })
}

fn append_capped(dst: &mut Vec<u8>, chunk: &[u8], cap: Option<usize>) {
    match cap {
        Some(limit) => {
            if dst.len() < limit {
                let remaining = limit - dst.len();
                let take = remaining.min(chunk.len());
                dst.extend_from_slice(&chunk[..take]);
            }
        }
        None => dst.extend_from_slice(chunk),
    }
}

/// Execute `git <args...>` with non-interactive env hardening and wall-clock timeout.
pub fn run_git_args(
    repo_path: &Path,
    args: &[&str],
    timeout_secs: u64,
) -> Result<GitCommandOutput, TsugiError> {
    run_git_args_with_env(repo_path, args, &[], None, timeout_secs)
}

/// Execute `git <args...>` with custom env overrides, optional stdin payload,
/// non-interactive env hardening, and wall-clock timeout.
pub fn run_git_args_with_env(
    repo_path: &Path,
    args: &[&str],
    env: &[(&str, &str)],
    stdin_bytes: Option<&[u8]>,
    timeout_secs: u64,
) -> Result<GitCommandOutput, TsugiError> {
    let raw = run_git_args_raw(repo_path, args, env, stdin_bytes, timeout_secs)?;
    Ok(GitCommandOutput {
        success: !raw.timed_out && raw.status.is_some_and(|s| s.success()),
        exit_code: raw.status.and_then(|s| s.code()),
        stdout: String::from_utf8_lossy(&raw.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&raw.stderr).into_owned(),
        timed_out: raw.timed_out,
    })
}

pub(crate) fn run_git_args_raw(
    repo_path: &Path,
    args: &[&str],
    env: &[(&str, &str)],
    stdin_bytes: Option<&[u8]>,
    timeout_secs: u64,
) -> Result<RawProcessOutput, TsugiError> {
    let owned_args: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let spec = ProcessSpec {
        program: "git",
        args: &owned_args,
        cwd: repo_path,
        timeout: Duration::from_secs(timeout_secs),
        env,
        non_interactive_git: true,
        max_stdout_bytes: None,
        max_stderr_bytes: None,
        windows_cmd_fallback: false,
        stdin_bytes,
    };
    run_process(&spec, CaptureMode::RawBytes)
}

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
        let spec = ProcessSpec {
            program: &parts[0],
            args: &parts[1..],
            cwd: repo_path,
            timeout,
            env: &[],
            non_interactive_git: true,
            max_stdout_bytes: None,
            max_stderr_bytes: None,
            windows_cmd_fallback: false,
            stdin_bytes: None,
        };
        let raw = run_process(&spec, CaptureMode::ObservedLines(observer)).map_err(|e| {
            TsugiError::ExecutionFailed {
                cmd: cmd.to_string(),
                reason: match e {
                    TsugiError::ExecutionFailed { reason, .. } => reason,
                    other => other.to_string(),
                },
            }
        })?;

        if raw.timed_out {
            return Err(TsugiError::ExecutionFailed {
                cmd: cmd.to_string(),
                reason: format!(
                    "Timed out after {}s (check network, SSH passphrase, or credential helper)",
                    timeout.as_secs()
                ),
            });
        }

        let status = raw.status.ok_or_else(|| TsugiError::ExecutionFailed {
            cmd: cmd.to_string(),
            reason: "Failed to collect git process exit status".to_string(),
        })?;

        let stdout = String::from_utf8_lossy(&raw.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&raw.stderr).into_owned();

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

fn pump_lines<R: Read>(reader: R, is_stderr: bool, tx: mpsc::Sender<(bool, Vec<u8>)>) {
    let mut buf_reader = BufReader::new(reader);
    let mut byte_buf = Vec::new();
    let mut chunk = [0u8; 512];

    loop {
        match buf_reader.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                for &b in &chunk[..n] {
                    if b == b'\n' || b == b'\r' {
                        let line = String::from_utf8_lossy(&byte_buf);
                        let keep = !line.trim().is_empty();
                        if keep && tx.send((is_stderr, std::mem::take(&mut byte_buf))).is_err() {
                            return;
                        }
                        byte_buf.clear();
                    } else {
                        byte_buf.push(b);
                    }
                }
            }
        }
    }

    if !byte_buf.is_empty() {
        let line = String::from_utf8_lossy(&byte_buf);
        if !line.trim().is_empty() {
            let _ = tx.send((is_stderr, byte_buf));
        }
    }
}

fn pump_raw_bytes<R: Read>(reader: R, is_stderr: bool, tx: mpsc::Sender<(bool, Vec<u8>)>) {
    let mut buf_reader = BufReader::new(reader);
    let mut chunk = [0u8; 2048];

    loop {
        match buf_reader.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if tx.send((is_stderr, chunk[..n].to_vec())).is_err() {
                    return;
                }
            }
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

    #[test]
    fn test_run_process_raw_bytes_preserves_newlines_and_caps_output() {
        let tmp = TempDir::new().unwrap();
        let (prog, args) = if cfg!(windows) {
            ("cmd", vec!["/C".to_string(), "echo line1&echo.&echo line2".to_string()])
        } else {
            ("sh", vec!["-c".to_string(), "printf 'line1\\n\\nline2\\n'".to_string()])
        };
        let spec = ProcessSpec {
            program: prog,
            args: &args,
            cwd: tmp.path(),
            timeout: Duration::from_secs(10),
            env: &[],
            non_interactive_git: true,
            max_stdout_bytes: None,
            max_stderr_bytes: None,
            windows_cmd_fallback: false,
            stdin_bytes: None,
        };
        let out = run_process(&spec, CaptureMode::RawBytes).unwrap();
        assert!(!out.timed_out);
        assert!(out.status.unwrap().success());
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("line1") && text.contains("line2"));
        assert!(text.lines().count() >= 3, "expected blank line preserved, got: {text:?}");

        let capped_spec = ProcessSpec {
            max_stdout_bytes: Some(5),
            ..spec
        };
        let capped = run_process(&capped_spec, CaptureMode::RawBytes).unwrap();
        assert_eq!(capped.stdout.len(), 5);
    }

    #[test]
    fn test_run_process_timeout_kills_hanging_child() {
        let tmp = TempDir::new().unwrap();
        let (prog, args) = if cfg!(windows) {
            (
                "powershell",
                vec![
                    "-NoProfile".to_string(),
                    "-Command".to_string(),
                    "Start-Sleep -Seconds 10".to_string(),
                ],
            )
        } else {
            ("sh", vec!["-c".to_string(), "sleep 10".to_string()])
        };
        let spec = ProcessSpec {
            program: prog,
            args: &args,
            cwd: tmp.path(),
            timeout: Duration::from_millis(300),
            env: &[],
            non_interactive_git: false,
            max_stdout_bytes: None,
            max_stderr_bytes: None,
            windows_cmd_fallback: false,
            stdin_bytes: None,
        };
        let out = run_process(&spec, CaptureMode::RawBytes).unwrap();
        assert!(out.timed_out, "expected child process to time out and be killed");
    }

    #[test]
    fn test_normalize_windows_program_candidates_and_git_stdin() {
        let npm = normalize_windows_program_candidates("npm");
        if cfg!(windows) {
            assert_eq!(npm, vec!["npm.cmd", "npm"]);
            assert_eq!(
                normalize_windows_program_candidates("bundle"),
                vec!["bundle.cmd", "bundle.bat", "bundle"]
            );
        } else {
            assert_eq!(npm, vec!["npm"]);
        }

        let tmp = TempDir::new().unwrap();
        let _repo = git2::Repository::init(tmp.path()).unwrap();
        let out = run_git_args_with_env(
            tmp.path(),
            &["hash-object", "--stdin"],
            &[],
            Some(b"hello executor"),
            10,
        )
        .unwrap();
        assert!(out.success);
        assert_eq!(out.stdout.trim().len(), 40);
    }
}
