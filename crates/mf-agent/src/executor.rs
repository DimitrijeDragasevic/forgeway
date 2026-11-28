//! Live OS-sandboxed process executor (`product-plan.md §3.3`) spawning
//! network-denied `SandboxCommandPlan` processes with scrubbed environments,
//! `kill_on_drop(true)`, 4 MiB bounded output capture, and wall-clock timeouts.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use mf_protocol::AgentSandboxBackend;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use crate::sandbox::{
    build_sandbox_command, normalize_seatbelt_temp_env, scrub_environment_for_agent,
    validate_and_canonicalize_worktree, SandboxCommandPlan,
};
use crate::AgentError;

/// Maximum bytes retained per stream (`stdout` / `stderr`) from a sandboxed child process (4 MiB).
pub const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

/// Captured outcome of executing a [`SandboxCommandPlan`] inside an isolated worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxExecutionResult {
    pub backend: AgentSandboxBackend,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_ms: u64,
    pub stdout_utf8: String,
    pub stderr_utf8: String,
    pub network_denied: bool,
}

impl SandboxExecutionResult {
    /// Returns `true` when the sandboxed process completed before timeout with exit code `0`.
    pub fn succeeded(&self) -> bool {
        !self.timed_out && self.exit_code == Some(0)
    }
}

/// Executes a prepared [`SandboxCommandPlan`] inside `worktree_dir` with:
/// - `env_clear()` + only scrubbed `plan.env` variables,
/// - `current_dir` pinned to the validated canonical `worktree_dir`,
/// - `kill_on_drop(true)`,
/// - bounded `stdout` / `stderr` capture ([`MAX_OUTPUT_BYTES`]) with excess-stream draining,
/// - strict wall-clock `timeout`.
pub async fn execute_sandbox_command(
    plan: &SandboxCommandPlan,
    worktree_dir: &Path,
    timeout: Duration,
) -> Result<SandboxExecutionResult, AgentError> {
    if timeout.is_zero() {
        return Err(AgentError::InvalidSandboxCommand(
            "sandbox execution timeout must be greater than zero".to_string(),
        ));
    }
    if !plan.network_denied {
        return Err(AgentError::InvalidSandboxCommand(
            "refusing to execute sandbox command plan without network_denied=true".to_string(),
        ));
    }
    if plan.program.trim().is_empty() || plan.program.contains('\0') {
        return Err(AgentError::InvalidSandboxCommand(
            "sandbox program must be non-empty and free of NUL bytes".to_string(),
        ));
    }
    if plan.args.iter().any(|arg| arg.contains('\0')) {
        return Err(AgentError::InvalidSandboxCommand(
            "sandbox arguments must not contain NUL bytes".to_string(),
        ));
    }

    let canonical_wt = validate_and_canonicalize_worktree(worktree_dir)?;

    if plan.backend == AgentSandboxBackend::MacosSeatbelt {
        let profile = plan.seatbelt_profile.as_deref().ok_or_else(|| {
            AgentError::InvalidSandboxCommand(
                "MacosSeatbelt plan is missing seatbelt_profile".to_string(),
            )
        })?;
        if !profile.contains("(deny network*)") {
            return Err(AgentError::InvalidSandboxCommand(
                "MacosSeatbelt profile must enforce `(deny network*)`".to_string(),
            ));
        }
        let expected_subpath = format!("(subpath \"{canonical_wt}\")");
        if !profile.contains(&expected_subpath) {
            return Err(AgentError::InvalidWorktree {
                path: worktree_dir.display().to_string(),
                reason: format!(
                    "worktree `{canonical_wt}` does not match authorized Seatbelt profile subpath"
                ),
            });
        }
    }

    // Defense-in-depth: re-apply environment scrubbing even if caller constructed `SandboxCommandPlan` manually.
    let mut clean_env = scrub_environment_for_agent(&plan.env);
    if plan.backend == AgentSandboxBackend::MacosSeatbelt {
        normalize_seatbelt_temp_env(&mut clean_env, &canonical_wt);
    }

    let started = Instant::now();
    let mut cmd = Command::new(&plan.program);
    cmd.args(&plan.args)
        .current_dir(&canonical_wt)
        .env_clear()
        .envs(&clean_env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd.spawn().map_err(|e| {
        AgentError::Io(std::io::Error::new(
            e.kind(),
            format!("failed spawning sandbox program `{}`: {e}", plan.program),
        ))
    })?;

    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| AgentError::InvalidSandboxCommand("missing piped stdout".to_string()))?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| AgentError::InvalidSandboxCommand("missing piped stderr".to_string()))?;

    let stdout_task = tokio::spawn(read_bounded_stream(stdout_pipe, MAX_OUTPUT_BYTES));
    let stderr_task = tokio::spawn(read_bounded_stream(stderr_pipe, MAX_OUTPUT_BYTES));

    let wait_outcome = tokio::time::timeout(timeout, child.wait()).await;
    let duration_ms = started.elapsed().as_millis() as u64;

    match wait_outcome {
        Ok(wait_res) => {
            let status = wait_res?;
            let stdout_bytes = stdout_task.await.unwrap_or_else(|_| Ok(Vec::new()))?;
            let stderr_bytes = stderr_task.await.unwrap_or_else(|_| Ok(Vec::new()))?;

            Ok(SandboxExecutionResult {
                backend: plan.backend,
                exit_code: status.code(),
                timed_out: false,
                duration_ms,
                stdout_utf8: String::from_utf8_lossy(&stdout_bytes).into_owned(),
                stderr_utf8: String::from_utf8_lossy(&stderr_bytes).into_owned(),
                network_denied: plan.network_denied,
            })
        }
        Err(_elapsed) => {
            let _ = child.kill().await;
            let _ = child.wait().await;

            let stdout_bytes = tokio::time::timeout(Duration::from_millis(100), stdout_task)
                .await
                .ok()
                .and_then(Result::ok)
                .and_then(Result::ok)
                .unwrap_or_default();
            let stderr_bytes = tokio::time::timeout(Duration::from_millis(100), stderr_task)
                .await
                .ok()
                .and_then(Result::ok)
                .and_then(Result::ok)
                .unwrap_or_default();

            Ok(SandboxExecutionResult {
                backend: plan.backend,
                exit_code: None,
                timed_out: true,
                duration_ms,
                stdout_utf8: String::from_utf8_lossy(&stdout_bytes).into_owned(),
                stderr_utf8: String::from_utf8_lossy(&stderr_bytes).into_owned(),
                network_denied: plan.network_denied,
            })
        }
    }
}

/// Convenience helper that builds a [`SandboxCommandPlan`] with [`build_sandbox_command`]
/// and immediately runs it via [`execute_sandbox_command`].
pub async fn run_command_in_sandbox(
    backend: AgentSandboxBackend,
    worktree_dir: &Path,
    inner_cmd: &[String],
    raw_env: &BTreeMap<String, String>,
    timeout: Duration,
) -> Result<SandboxExecutionResult, AgentError> {
    let plan = build_sandbox_command(backend, worktree_dir, inner_cmd, raw_env)?;
    execute_sandbox_command(&plan, worktree_dir, timeout).await
}

async fn read_bounded_stream<R>(mut reader: R, max_bytes: usize) -> std::io::Result<Vec<u8>>
where
    R: AsyncRead + Unpin,
{
    let mut retained = Vec::new();
    let mut chunk = [0u8; 8192];

    loop {
        let n = reader.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        if retained.len() < max_bytes {
            let remaining = max_bytes - retained.len();
            let take = remaining.min(n);
            retained.extend_from_slice(&chunk[..take]);
        }
        // Continue draining any bytes beyond `max_bytes` so the child process never
        // blocks on a full pipe buffer before exiting.
    }

    Ok(retained)
}
