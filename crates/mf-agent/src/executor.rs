//! Live OS-sandboxed process executor (`product-plan.md §3.3`) spawning
//! network-denied `SandboxCommandPlan` processes with scrubbed environments,
//! strict Seatbelt S-expression & bubblewrap argument validation, per-execution
//! private temp directories, `kill_on_drop(true)`, 4 MiB bounded output capture,
//! and wall-clock timeouts.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use mf_protocol::{AgentSandboxBackend, BuildTimingReport};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use crate::sandbox::{
    build_sandbox_command, build_sandbox_command_with_policy, is_allowed_env_key,
    normalize_seatbelt_temp_env, scrub_environment_for_agent, validate_and_canonicalize_worktree,
    SandboxCommandPlan, SandboxNetworkPolicy,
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

/// RAII cleanup guard for a per-execution private sandbox temporary directory (`0o700`).
struct PrivateTempDirGuard {
    path: PathBuf,
    cleanup_on_drop: bool,
}

impl PrivateTempDirGuard {
    fn prepare(path_str: &str) -> Result<Self, AgentError> {
        let path = PathBuf::from(path_str);
        match fs::symlink_metadata(&path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                    return Err(AgentError::InvalidSandboxCommand(format!(
                        "sandbox private temp dir `{path_str}` must be a real directory, not a symlink or file"
                    )));
                }
                Ok(Self {
                    path,
                    cleanup_on_drop: false,
                })
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    let mut builder = fs::DirBuilder::new();
                    builder.mode(0o700);
                    builder.create(&path)?;
                }
                #[cfg(not(unix))]
                {
                    fs::create_dir(&path)?;
                }
                Ok(Self {
                    path,
                    cleanup_on_drop: true,
                })
            }
            Err(e) => Err(AgentError::Io(e)),
        }
    }
}

impl Drop for PrivateTempDirGuard {
    fn drop(&mut self) {
        if self.cleanup_on_drop {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Executes a prepared [`SandboxCommandPlan`] inside `worktree_dir` with:
/// - full Seatbelt S-expression validation (macOS) or arity-aware `bwrap` flag validation (Linux),
/// - fail-closed rejection of unsupported runtimes (`MicroVm`),
/// - `env_clear()` + only scrubbed `plan.env` variables,
/// - per-execution private temp dir (`0o700`, cleaned up on drop),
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
    let mut clean_env = scrub_environment_for_agent(&plan.env);
    let mut _private_tmp_guard: Option<PrivateTempDirGuard> = None;

    match plan.backend {
        AgentSandboxBackend::MacosSeatbelt => {
            if plan.program != "/usr/bin/sandbox-exec" {
                return Err(AgentError::InvalidSandboxCommand(format!(
                    "MacosSeatbelt plan must invoke `/usr/bin/sandbox-exec`, got `{}`",
                    plan.program
                )));
            }
            let profile = plan.seatbelt_profile.as_deref().ok_or_else(|| {
                AgentError::InvalidSandboxCommand(
                    "MacosSeatbelt plan is missing seatbelt_profile".to_string(),
                )
            })?;
            if plan.args.len() < 4
                || plan.args[0] != "-p"
                || plan.args[1] != profile
                || plan.args[2] != "--"
                || plan.args[3].trim().is_empty()
            {
                return Err(AgentError::InvalidSandboxCommand(
                    "MacosSeatbelt plan args must start with `-p <seatbelt_profile> -- <executable>`"
                        .to_string(),
                ));
            }

            let authorized_private_tmp = validate_seatbelt_profile(profile, &canonical_wt)
                .map_err(|err| match err {
                    AgentError::InvalidWorktree { reason, .. } => AgentError::InvalidWorktree {
                        path: worktree_dir.display().to_string(),
                        reason,
                    },
                    other => other,
                })?;

            if let Some(ptmp) = authorized_private_tmp {
                _private_tmp_guard = Some(PrivateTempDirGuard::prepare(&ptmp)?);
                normalize_seatbelt_temp_env(&mut clean_env, &ptmp);
            } else {
                normalize_seatbelt_temp_env(&mut clean_env, &canonical_wt);
            }
        }
        AgentSandboxBackend::LinuxBubblewrap => {
            if plan.program != "bwrap" && plan.program != "/usr/bin/bwrap" {
                return Err(AgentError::InvalidSandboxCommand(format!(
                    "LinuxBubblewrap plan must invoke `bwrap` or `/usr/bin/bwrap`, got `{}`",
                    plan.program
                )));
            }
            validate_bwrap_args(&plan.args, &canonical_wt)?;
            clean_env.insert("HOME".to_string(), "/tmp".to_string());
            clean_env.insert("TMPDIR".to_string(), "/tmp".to_string());
            clean_env.insert("TMP".to_string(), "/tmp".to_string());
            clean_env.insert("TEMP".to_string(), "/tmp".to_string());
        }
        AgentSandboxBackend::MicroVm => {
            return Err(AgentError::UnsupportedRuntime(
                "MicroVm sandbox backend is not implemented on this host; refusing execution"
                    .to_string(),
            ));
        }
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

/// Captured outcome of executing and profiling a sandboxed command with Peak RSS & CPU timing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeasuredSandboxExecution {
    pub report: BuildTimingReport,
    pub backend: AgentSandboxBackend,
    pub timed_out: bool,
    pub stdout_utf8: String,
    pub stderr_utf8: String,
}

/// Synchronous, network-denied, `env_clear()` OS-sandboxed command profiler capturing
/// wall-clock duration, `/usr/bin/time` Peak RSS (MB), user/sys CPU ms, and bounded output.
pub fn measure_command_in_sandbox_blocking(
    label: impl Into<String>,
    backend: AgentSandboxBackend,
    worktree_dir: &Path,
    inner_cmd: &[String],
    raw_env: &BTreeMap<String, String>,
    timeout: Duration,
) -> Result<MeasuredSandboxExecution, AgentError> {
    if timeout.is_zero() {
        return Err(AgentError::InvalidSandboxCommand(
            "sandbox execution timeout must be greater than zero".to_string(),
        ));
    }
    let label_str = label.into();
    let display_cmd = inner_cmd.join(" ");
    let plan = build_sandbox_command(backend, worktree_dir, inner_cmd, raw_env)?;
    let canonical_wt = validate_and_canonicalize_worktree(worktree_dir)?;
    let mut clean_env = scrub_environment_for_agent(&plan.env);
    let mut _private_tmp_guard: Option<PrivateTempDirGuard> = None;

    match plan.backend {
        AgentSandboxBackend::MacosSeatbelt => {
            let profile = plan.seatbelt_profile.as_deref().ok_or_else(|| {
                AgentError::InvalidSandboxCommand(
                    "MacosSeatbelt plan is missing seatbelt_profile".to_string(),
                )
            })?;
            let authorized_private_tmp = validate_seatbelt_profile(profile, &canonical_wt)?;
            if let Some(ptmp) = authorized_private_tmp {
                _private_tmp_guard = Some(PrivateTempDirGuard::prepare(&ptmp)?);
                normalize_seatbelt_temp_env(&mut clean_env, &ptmp);
            } else {
                normalize_seatbelt_temp_env(&mut clean_env, &canonical_wt);
            }
        }
        AgentSandboxBackend::LinuxBubblewrap => {
            validate_bwrap_args(&plan.args, &canonical_wt)?;
            clean_env.insert("HOME".to_string(), "/tmp".to_string());
            clean_env.insert("TMPDIR".to_string(), "/tmp".to_string());
            clean_env.insert("TMP".to_string(), "/tmp".to_string());
            clean_env.insert("TEMP".to_string(), "/tmp".to_string());
        }
        AgentSandboxBackend::MicroVm => {
            return Err(AgentError::UnsupportedRuntime(
                "MicroVm sandbox backend is not implemented on this host; refusing execution"
                    .to_string(),
            ));
        }
    }

    let time_bin = Path::new("/usr/bin/time");
    let use_time_wrapper =
        time_bin.is_file() && cfg!(any(target_os = "macos", target_os = "linux"));

    let mut cmd = if use_time_wrapper {
        let mut c = std::process::Command::new(time_bin);
        #[cfg(target_os = "macos")]
        c.arg("-l");
        #[cfg(target_os = "linux")]
        c.arg("-v");
        c.arg(&plan.program);
        c.args(&plan.args);
        c
    } else {
        let mut c = std::process::Command::new(&plan.program);
        c.args(&plan.args);
        c
    };

    cmd.current_dir(&canonical_wt)
        .env_clear()
        .envs(&clean_env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let started = Instant::now();
    let mut child = cmd.spawn().map_err(|e| {
        let hint = if plan.program == "bwrap" {
            match e.kind() {
                std::io::ErrorKind::NotFound => {
                    " (hint: install bubblewrap, e.g. `sudo apt-get install -y bubblewrap`, or run `makefast doctor`)"
                }
                std::io::ErrorKind::PermissionDenied => {
                    " (hint: on Ubuntu 24.04+, enable unprivileged user namespaces via `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0`, or run `makefast doctor`)"
                }
                _ => " (hint: run `makefast doctor` to inspect Linux bubblewrap sandbox readiness)",
            }
        } else {
            ""
        };
        AgentError::Io(std::io::Error::new(
            e.kind(),
            format!("failed spawning sandboxed command `{}`: {e}{hint}", plan.program),
        ))
    })?;

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let stdout_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stdout_pipe.take() {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = std::io::Read::read(&mut r, &mut chunk) {
                if n == 0 {
                    break;
                }
                if buf.len() < MAX_OUTPUT_BYTES {
                    let take = (MAX_OUTPUT_BYTES - buf.len()).min(n);
                    buf.extend_from_slice(&chunk[..take]);
                }
            }
        }
        buf
    });
    let stderr_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stderr_pipe.take() {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = std::io::Read::read(&mut r, &mut chunk) {
                if n == 0 {
                    break;
                }
                if buf.len() < MAX_OUTPUT_BYTES {
                    let take = (MAX_OUTPUT_BYTES - buf.len()).min(n);
                    buf.extend_from_slice(&chunk[..take]);
                }
            }
        }
        buf
    });

    let deadline = started + timeout;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait()? {
            Some(st) => break Some(st),
            None => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    #[cfg(unix)]
                    {
                        let pid = child.id() as i32;
                        if pid > 0 {
                            // SAFETY: child was placed in its own process group (`process_group(0)`).
                            unsafe {
                                let _ = libc::kill(-pid, libc::SIGKILL);
                            }
                        }
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
        }
    };

    let duration_ms = started.elapsed().as_millis() as u64;
    let stdout_bytes = stdout_thread.join().unwrap_or_default();
    let stderr_bytes = stderr_thread.join().unwrap_or_default();
    let raw_stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();
    let (peak_rss_mb, cpu_user_ms, cpu_sys_ms, clean_stderr) = if use_time_wrapper {
        parse_and_strip_time_stderr(&raw_stderr)
    } else {
        (0.0, 0, 0, raw_stderr)
    };

    let exit_code = status.and_then(|s| s.code()).unwrap_or(-1);
    let succeeded = !timed_out && status.is_some_and(|s| s.success());

    Ok(MeasuredSandboxExecution {
        report: BuildTimingReport {
            label: label_str,
            command: display_cmd,
            duration_ms,
            peak_rss_mb,
            cpu_user_ms,
            cpu_sys_ms,
            exit_code,
            succeeded,
            artifact_size_bytes: None,
        },
        backend: plan.backend,
        timed_out,
        stdout_utf8: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr_utf8: clean_stderr,
    })
}

/// Spawns a background local HTTP server inside an OS sandbox under
/// [`SandboxNetworkPolicy::LoopbackOnly`] (`env_clear()`, private temp dir, dedicated Unix
/// process group), returning `(child, optional_private_tmp_path_for_cleanup)`.
pub fn spawn_loopback_server_in_sandbox(
    backend: AgentSandboxBackend,
    worktree_dir: &Path,
    inner_cmd: &[String],
    raw_env: &BTreeMap<String, String>,
    port: u16,
) -> Result<(std::process::Child, Option<PathBuf>), AgentError> {
    let policy = SandboxNetworkPolicy::LoopbackOnly { port };
    let plan =
        build_sandbox_command_with_policy(backend, worktree_dir, inner_cmd, raw_env, policy)?;
    let canonical_wt = validate_and_canonicalize_worktree(worktree_dir)?;
    let mut clean_env = scrub_environment_for_agent(&plan.env);
    clean_env.insert("PORT".to_string(), port.to_string());
    clean_env.insert("HOST".to_string(), "127.0.0.1".to_string());
    let mut private_tmp_to_clean: Option<PathBuf> = None;

    match plan.backend {
        AgentSandboxBackend::MacosSeatbelt => {
            let profile = plan.seatbelt_profile.as_deref().ok_or_else(|| {
                AgentError::InvalidSandboxCommand(
                    "MacosSeatbelt plan is missing seatbelt_profile".to_string(),
                )
            })?;
            let authorized_private_tmp =
                validate_seatbelt_profile_with_policy(profile, &canonical_wt, policy)?;
            if let Some(ptmp) = authorized_private_tmp {
                let mut guard = PrivateTempDirGuard::prepare(&ptmp)?;
                guard.cleanup_on_drop = false;
                private_tmp_to_clean = Some(guard.path.clone());
                normalize_seatbelt_temp_env(&mut clean_env, &ptmp);
            } else {
                normalize_seatbelt_temp_env(&mut clean_env, &canonical_wt);
            }
        }
        AgentSandboxBackend::LinuxBubblewrap => {
            validate_bwrap_args_with_policy(&plan.args, &canonical_wt, policy)?;
            clean_env.insert("HOME".to_string(), "/tmp".to_string());
            clean_env.insert("TMPDIR".to_string(), "/tmp".to_string());
            clean_env.insert("TMP".to_string(), "/tmp".to_string());
            clean_env.insert("TEMP".to_string(), "/tmp".to_string());
        }
        AgentSandboxBackend::MicroVm => {
            return Err(AgentError::UnsupportedRuntime(
                "MicroVm sandbox backend is not implemented on this host; refusing execution"
                    .to_string(),
            ));
        }
    }

    let mut cmd = std::process::Command::new(&plan.program);
    cmd.args(&plan.args)
        .current_dir(&canonical_wt)
        .env_clear()
        .envs(&clean_env)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    match cmd.spawn() {
        Ok(child) => Ok((child, private_tmp_to_clean)),
        Err(e) => {
            if let Some(ref ptmp) = private_tmp_to_clean {
                let _ = fs::remove_dir_all(ptmp);
            }
            Err(AgentError::Io(std::io::Error::new(
                e.kind(),
                format!(
                    "failed spawning sandboxed loopback server `{}`: {e}",
                    plan.program
                ),
            )))
        }
    }
}

fn parse_and_strip_time_stderr(raw_stderr: &str) -> (f64, u64, u64, String) {
    let mut peak_rss_mb = 0.0f64;
    let mut user_ms = 0u64;
    let mut sys_ms = 0u64;
    let mut kept_lines = Vec::new();
    let mut in_time_block = false;

    for line in raw_stderr.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        let is_macos_real_line =
            lower.contains(" real ") && lower.contains(" user ") && lower.contains(" sys");
        let is_linux_header = lower.starts_with("command being timed:");

        if is_macos_real_line || is_linux_header {
            in_time_block = true;
        }

        if in_time_block {
            if is_macos_real_line {
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                for pair in parts.windows(2) {
                    if pair[1].eq_ignore_ascii_case("user") {
                        if let Ok(secs) = pair[0].parse::<f64>() {
                            user_ms = (secs.max(0.0) * 1000.0).round() as u64;
                        }
                    } else if pair[1].eq_ignore_ascii_case("sys") {
                        if let Ok(secs) = pair[0].parse::<f64>() {
                            sys_ms = (secs.max(0.0) * 1000.0).round() as u64;
                        }
                    }
                }
            } else if lower.contains("maximum resident set size") {
                if cfg!(target_os = "macos") {
                    if let Some(first_tok) = trimmed.split_whitespace().next() {
                        if let Ok(bytes) = first_tok.parse::<u64>() {
                            peak_rss_mb =
                                ((bytes as f64) / (1024.0 * 1024.0) * 100.0).round() / 100.0;
                        }
                    }
                } else if let Some(colon_val) = trimmed.rsplit(':').next() {
                    if let Ok(kbytes) = colon_val.trim().parse::<u64>() {
                        peak_rss_mb = ((kbytes as f64) / 1024.0 * 100.0).round() / 100.0;
                    }
                }
            } else if lower.starts_with("user time (seconds):") {
                if let Some(v) = trimmed
                    .rsplit(':')
                    .next()
                    .and_then(|s| s.trim().parse::<f64>().ok())
                {
                    user_ms = (v.max(0.0) * 1000.0).round() as u64;
                }
            } else if lower.starts_with("system time (seconds):") {
                if let Some(v) = trimmed
                    .rsplit(':')
                    .next()
                    .and_then(|s| s.trim().parse::<f64>().ok())
                {
                    sys_ms = (v.max(0.0) * 1000.0).round() as u64;
                }
            }
        } else {
            kept_lines.push(line);
        }
    }

    (peak_rss_mb, user_ms, sys_ms, kept_lines.join("\n"))
}

// ---------------------------------------------------------------------------
// Seatbelt S-expression parser & security validator
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum SExpr {
    Atom(String),
    Str(String),
    Regex(String),
    List(Vec<SExpr>),
}

impl SExpr {
    fn as_atom(&self) -> Option<&str> {
        match self {
            SExpr::Atom(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            SExpr::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_list(&self) -> Option<&[SExpr]> {
        match self {
            SExpr::List(items) => Some(items.as_slice()),
            _ => None,
        }
    }
}

fn parse_sbpl_sexprs(input: &str) -> Result<Vec<SExpr>, AgentError> {
    let bytes = input.as_bytes();
    let mut pos = 0usize;
    let mut stack: Vec<Vec<SExpr>> = Vec::new();
    let mut top: Vec<SExpr> = Vec::new();

    let push_expr = |expr: SExpr, stack: &mut Vec<Vec<SExpr>>, top: &mut Vec<SExpr>| {
        if let Some(current) = stack.last_mut() {
            current.push(expr);
        } else {
            top.push(expr);
        }
    };

    while pos < bytes.len() {
        let b = bytes[pos];
        if b.is_ascii_whitespace() {
            pos += 1;
            continue;
        }
        // Strip SBPL line comments `; ... \n`.
        if b == b';' {
            while pos < bytes.len() && bytes[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        if b == b'(' {
            stack.push(Vec::new());
            pos += 1;
            continue;
        }
        if b == b')' {
            let list = stack.pop().ok_or_else(|| {
                AgentError::InvalidSandboxCommand(
                    "malformed Seatbelt profile: unmatched closing `)`".to_string(),
                )
            })?;
            push_expr(SExpr::List(list), &mut stack, &mut top);
            pos += 1;
            continue;
        }
        // Regex literal `#"..."`
        if b == b'#' && pos + 1 < bytes.len() && bytes[pos + 1] == b'"' {
            pos += 2;
            let s = read_sbpl_quoted_string(input, &mut pos)?;
            push_expr(SExpr::Regex(s), &mut stack, &mut top);
            continue;
        }
        // String literal `"..."`
        if b == b'"' {
            pos += 1;
            let s = read_sbpl_quoted_string(input, &mut pos)?;
            push_expr(SExpr::Str(s), &mut stack, &mut top);
            continue;
        }

        // Atom token
        let start = pos;
        while pos < bytes.len()
            && !bytes[pos].is_ascii_whitespace()
            && !matches!(bytes[pos], b'(' | b')' | b';' | b'"')
        {
            pos += 1;
        }
        let atom = &input[start..pos];
        if atom.is_empty() {
            return Err(AgentError::InvalidSandboxCommand(
                "malformed Seatbelt profile: unexpected token".to_string(),
            ));
        }
        push_expr(SExpr::Atom(atom.to_string()), &mut stack, &mut top);
    }

    if !stack.is_empty() {
        return Err(AgentError::InvalidSandboxCommand(
            "malformed Seatbelt profile: unclosed `(`".to_string(),
        ));
    }

    Ok(top)
}

fn read_sbpl_quoted_string(input: &str, pos: &mut usize) -> Result<String, AgentError> {
    let bytes = input.as_bytes();
    let mut out = String::new();
    while *pos < bytes.len() {
        let ch = input[*pos..].chars().next().ok_or_else(|| {
            AgentError::InvalidSandboxCommand("malformed Seatbelt string literal".to_string())
        })?;
        *pos += ch.len_utf8();
        if ch == '\\' {
            let esc = input[*pos..].chars().next().ok_or_else(|| {
                AgentError::InvalidSandboxCommand(
                    "malformed Seatbelt profile: trailing backslash in string".to_string(),
                )
            })?;
            *pos += esc.len_utf8();
            out.push(esc);
        } else if ch == '"' {
            return Ok(out);
        } else {
            out.push(ch);
        }
    }
    Err(AgentError::InvalidSandboxCommand(
        "malformed Seatbelt profile: unterminated string literal".to_string(),
    ))
}

fn check_forbidden_sbpl_forms_recursive(
    expr: &SExpr,
    policy: SandboxNetworkPolicy,
) -> Result<(), AgentError> {
    let Some(items) = expr.as_list() else {
        return Ok(());
    };
    if let Some(head) = items.first().and_then(SExpr::as_atom) {
        let head_lower = head.to_ascii_lowercase();
        if head_lower == "import" {
            return Err(AgentError::InvalidSandboxCommand(
                "MacosSeatbelt profile must not contain `(import ...)` directives".to_string(),
            ));
        }
        if head_lower == "allow" {
            let has_filter = items[1..].iter().any(|child| child.as_list().is_some());
            for child in &items[1..] {
                if let Some(op) = child.as_atom() {
                    let op_lower = op.to_ascii_lowercase();
                    if op_lower == "default" {
                        return Err(AgentError::InvalidSandboxCommand(
                            "MacosSeatbelt profile must not contain `(allow default)`".to_string(),
                        ));
                    }
                    if op_lower.starts_with("network") {
                        match policy {
                            SandboxNetworkPolicy::DenyAll => {
                                return Err(AgentError::InvalidSandboxCommand(format!(
                                    "MacosSeatbelt profile must not allow network operation `{op}`"
                                )));
                            }
                            SandboxNetworkPolicy::LoopbackOnly { port } => {
                                if !is_valid_loopback_only_network_rule(items, &op_lower, port) {
                                    return Err(AgentError::InvalidSandboxCommand(format!(
                                        "MacosSeatbelt LoopbackOnly({port}) rejected non-loopback network rule `{op}`"
                                    )));
                                }
                            }
                        }
                    }
                    if op_lower == "file-read*" && !has_filter {
                        return Err(AgentError::InvalidSandboxCommand(
                            "MacosSeatbelt profile must not use unrestricted `(allow file-read*)`"
                                .to_string(),
                        ));
                    }
                    if op_lower == "mach-lookup" && !has_filter {
                        return Err(AgentError::InvalidSandboxCommand(
                            "MacosSeatbelt profile must not use unrestricted `(allow mach-lookup)`"
                                .to_string(),
                        ));
                    }
                    if (op_lower == "file-write*" || op_lower == "file*") && !has_filter {
                        return Err(AgentError::InvalidSandboxCommand(format!(
                            "MacosSeatbelt profile must not use unrestricted `(allow {op})`"
                        )));
                    }
                }
            }
        }
    }
    for child in items {
        check_forbidden_sbpl_forms_recursive(child, policy)?;
    }
    Ok(())
}

fn is_valid_loopback_only_network_rule(items: &[SExpr], op_lower: &str, port: u16) -> bool {
    // Expect strictly `(allow network-bind (local ip "localhost:<port>"))`,
    // `(allow network-inbound (local ip "localhost:<port>"))`, or
    // `(allow network-outbound (remote ip "localhost:*"))`.
    if items.len() != 3 {
        return false;
    }
    let Some(filter) = items[2].as_list() else {
        return false;
    };
    if filter.len() != 3 || filter[1].as_atom() != Some("ip") {
        return false;
    }
    let expected_port_target = format!("localhost:{port}");
    match (op_lower, filter[0].as_atom(), filter[2].as_str()) {
        ("network-bind" | "network-inbound", Some("local"), Some(target)) => {
            target == expected_port_target
        }
        ("network-outbound", Some("remote"), Some(target)) => {
            target == "localhost:*" || target == expected_port_target
        }
        _ => false,
    }
}

/// Parses and validates a macOS Seatbelt S-expression profile under `DenyAll`.
pub fn validate_seatbelt_profile(
    profile: &str,
    canonical_wt: &str,
) -> Result<Option<String>, AgentError> {
    validate_seatbelt_profile_with_policy(profile, canonical_wt, SandboxNetworkPolicy::DenyAll)
}

/// Parses and validates a macOS Seatbelt S-expression profile under an explicit
/// [`SandboxNetworkPolicy`].
pub fn validate_seatbelt_profile_with_policy(
    profile: &str,
    canonical_wt: &str,
    policy: SandboxNetworkPolicy,
) -> Result<Option<String>, AgentError> {
    let forms = parse_sbpl_sexprs(profile)?;
    if forms.is_empty() {
        return Err(AgentError::InvalidSandboxCommand(
            "MacosSeatbelt profile must not be empty".to_string(),
        ));
    }

    let mut has_version_1 = false;
    let mut deny_default_idx: Option<usize> = None;
    let mut first_allow_idx: Option<usize> = None;
    let mut has_deny_network_star = false;
    let mut worktree_write_allowed = false;
    let mut private_tmp_path: Option<String> = None;
    let mut last_allow_write_idx: Option<usize> = None;
    let mut deny_git_write_idx: Option<usize> = None;
    let mut git_subpath_denied = false;
    let mut git_literal_denied = false;

    let expected_git_path = format!("{canonical_wt}/.git");

    for (idx, form) in forms.iter().enumerate() {
        check_forbidden_sbpl_forms_recursive(form, policy)?;

        let Some(items) = form.as_list() else {
            return Err(AgentError::InvalidSandboxCommand(
                "MacosSeatbelt top-level entries must be S-expression lists".to_string(),
            ));
        };
        let Some(head) = items.first().and_then(SExpr::as_atom) else {
            return Err(AgentError::InvalidSandboxCommand(
                "MacosSeatbelt top-level form missing operator atom".to_string(),
            ));
        };

        match head {
            "version" => {
                if items.len() == 2 && items[1].as_atom() == Some("1") {
                    has_version_1 = true;
                }
            }
            "deny" => {
                let ops: Vec<&str> = items[1..].iter().filter_map(SExpr::as_atom).collect();
                let filters: Vec<&[SExpr]> = items[1..].iter().filter_map(SExpr::as_list).collect();

                if ops.contains(&"default") && filters.is_empty() {
                    deny_default_idx.get_or_insert(idx);
                }
                if ops.contains(&"network*") && filters.is_empty() {
                    has_deny_network_star = true;
                }
                if ops.iter().any(|op| *op == "file-write*" || *op == "file*") {
                    for f in &filters {
                        if f.len() == 2 {
                            match (f[0].as_atom(), f[1].as_str()) {
                                (Some("subpath"), Some(p)) if p == expected_git_path => {
                                    git_subpath_denied = true;
                                    deny_git_write_idx = Some(idx);
                                }
                                (Some("literal"), Some(p)) if p == expected_git_path => {
                                    git_literal_denied = true;
                                    deny_git_write_idx = Some(idx);
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            "allow" => {
                first_allow_idx.get_or_insert(idx);
                let ops: Vec<&str> = items[1..].iter().filter_map(SExpr::as_atom).collect();
                let filters: Vec<&[SExpr]> = items[1..].iter().filter_map(SExpr::as_list).collect();

                if ops
                    .iter()
                    .any(|op| op.starts_with("file-write") || *op == "file*")
                {
                    last_allow_write_idx = Some(idx);
                    for f in &filters {
                        if f.len() == 2 {
                            if let (Some(kind @ ("subpath" | "literal")), Some(path)) =
                                (f[0].as_atom(), f[1].as_str())
                            {
                                let trimmed = path.trim_end_matches('/');
                                if matches!(trimmed, "" | "/" | "/tmp" | "/private/tmp") {
                                    return Err(AgentError::InvalidSandboxCommand(format!(
                                        "MacosSeatbelt profile must not grant file-write* to shared path `{path}`"
                                    )));
                                }
                                if kind == "subpath" && path == canonical_wt {
                                    worktree_write_allowed = true;
                                } else if kind == "subpath" && path.contains("/mf-sandbox-") {
                                    private_tmp_path = Some(path.to_string());
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if !has_version_1 {
        return Err(AgentError::InvalidSandboxCommand(
            "MacosSeatbelt profile must declare `(version 1)`".to_string(),
        ));
    }
    let Some(dd_idx) = deny_default_idx else {
        return Err(AgentError::InvalidSandboxCommand(
            "MacosSeatbelt profile must enforce `(deny default)`".to_string(),
        ));
    };
    if let Some(al_idx) = first_allow_idx {
        if dd_idx > al_idx {
            return Err(AgentError::InvalidSandboxCommand(
                "MacosSeatbelt profile must declare `(deny default)` before any `(allow ...)` rule"
                    .to_string(),
            ));
        }
    }
    if !has_deny_network_star {
        return Err(AgentError::InvalidSandboxCommand(
            "MacosSeatbelt profile must enforce an active `(deny network*)` rule".to_string(),
        ));
    }
    if !worktree_write_allowed {
        return Err(AgentError::InvalidWorktree {
            path: canonical_wt.to_string(),
            reason: format!(
                "worktree `{canonical_wt}` does not match authorized Seatbelt profile subpath"
            ),
        });
    }
    if !git_subpath_denied || !git_literal_denied {
        return Err(AgentError::InvalidSandboxCommand(format!(
            "MacosSeatbelt profile must explicitly deny writes to `{expected_git_path}`"
        )));
    }
    if let (Some(last_allow), Some(deny_git)) = (last_allow_write_idx, deny_git_write_idx) {
        if deny_git <= last_allow {
            return Err(AgentError::InvalidSandboxCommand(
                "MacosSeatbelt profile must deny `.git` writes AFTER all `(allow file-write* ...)` rules"
                    .to_string(),
            ));
        }
    }

    Ok(private_tmp_path)
}

// ---------------------------------------------------------------------------
// Linux bubblewrap (`bwrap`) arity-aware argument validator
// ---------------------------------------------------------------------------

/// Validates Linux `bwrap` arguments strictly BEFORE the `--` command separator so
/// payload argv elements or flag values can never spoof required isolation flags.
pub fn validate_bwrap_args(args: &[String], canonical_wt: &str) -> Result<(), AgentError> {
    validate_bwrap_args_with_policy(args, canonical_wt, SandboxNetworkPolicy::DenyAll)
}

/// Validates Linux `bwrap` arguments under an explicit [`SandboxNetworkPolicy`].
pub fn validate_bwrap_args_with_policy(
    args: &[String],
    canonical_wt: &str,
    policy: SandboxNetworkPolicy,
) -> Result<(), AgentError> {
    let sep_idx = args.iter().position(|a| a == "--").ok_or_else(|| {
        AgentError::InvalidSandboxCommand(
            "LinuxBubblewrap args must include `--` separator before inner command".to_string(),
        )
    })?;
    if sep_idx + 1 >= args.len() || args[sep_idx + 1].trim().is_empty() {
        return Err(AgentError::InvalidSandboxCommand(
            "LinuxBubblewrap args must include a non-empty inner executable after `--`".to_string(),
        ));
    }

    let flags = &args[..sep_idx];
    let mut i = 0usize;
    let mut has_unshare_net = false;
    let mut has_new_session = false;
    let mut has_die_with_parent = false;
    let mut has_clearenv = false;
    let mut has_proc = false;
    let mut has_dev = false;
    let mut has_tmpfs_tmp = false;
    let mut has_chdir_workspace = false;
    let mut has_home_tmp = false;
    let mut workspace_bind_idx: Option<usize> = None;
    let mut git_ro_bind_idx: Option<usize> = None;

    let expected_git_host = format!("{canonical_wt}/.git");

    while i < flags.len() {
        let flag = flags[i].as_str();
        let flag_pos = i;
        match flag {
            "--share-net" => {
                return Err(AgentError::InvalidSandboxCommand(
                    "LinuxBubblewrap must NEVER pass `--share-net`".to_string(),
                ));
            }
            "--unshare-net" => {
                has_unshare_net = true;
                i += 1;
            }
            "--unshare-all"
            | "--unshare-user"
            | "--unshare-ipc"
            | "--unshare-pid"
            | "--unshare-uts"
            | "--unshare-cgroup"
            | "--unshare-cgroup-try"
            | "--as-pid-1" => {
                i += 1;
            }
            "--new-session" => {
                has_new_session = true;
                i += 1;
            }
            "--die-with-parent" => {
                has_die_with_parent = true;
                i += 1;
            }
            "--clearenv" => {
                has_clearenv = true;
                i += 1;
            }
            "--proc" | "--dev" | "--tmpfs" | "--chdir" | "--unsetenv" | "--dir" | "--hostname"
            | "--uid" | "--gid" => {
                if i + 1 >= flags.len() {
                    return Err(AgentError::InvalidSandboxCommand(format!(
                        "LinuxBubblewrap flag `{flag}` is missing its argument"
                    )));
                }
                let val = flags[i + 1].as_str();
                match flag {
                    "--proc" if val == "/proc" => has_proc = true,
                    "--dev" if val == "/dev" => has_dev = true,
                    "--tmpfs" if val == "/tmp" => has_tmpfs_tmp = true,
                    "--chdir" if val == "/workspace" => has_chdir_workspace = true,
                    _ => {}
                }
                i += 2;
            }
            "--bind" | "--bind-try" | "--ro-bind" | "--ro-bind-try" | "--dev-bind"
            | "--dev-bind-try" | "--symlink" | "--setenv" | "--chmod" => {
                if i + 2 >= flags.len() {
                    return Err(AgentError::InvalidSandboxCommand(format!(
                        "LinuxBubblewrap flag `{flag}` is missing its two arguments"
                    )));
                }
                let a = flags[i + 1].as_str();
                let b = flags[i + 2].as_str();

                if matches!(
                    flag,
                    "--bind"
                        | "--bind-try"
                        | "--ro-bind"
                        | "--ro-bind-try"
                        | "--dev-bind"
                        | "--dev-bind-try"
                ) {
                    let a_trim = a.trim_end_matches('/');
                    if matches!(a_trim, "" | "/" | "/home" | "/root" | "/etc/shadow")
                        || a_trim.contains("/.ssh")
                        || a_trim.contains("/.aws")
                        || a_trim.contains("/.kube")
                        || a_trim.contains("/.gnupg")
                        || a_trim.contains("/.makefast/signing.seed")
                    {
                        return Err(AgentError::InvalidSandboxCommand(format!(
                            "LinuxBubblewrap refuses binding sensitive host path `{a}`"
                        )));
                    }
                }

                match flag {
                    "--bind" if a == canonical_wt && b == "/workspace" => {
                        workspace_bind_idx = Some(flag_pos);
                    }
                    "--ro-bind" | "--ro-bind-try"
                        if a == expected_git_host && b == "/workspace/.git" =>
                    {
                        git_ro_bind_idx = Some(flag_pos);
                    }
                    "--setenv" => {
                        if !is_allowed_env_key(a) {
                            return Err(AgentError::InvalidSandboxCommand(format!(
                                "LinuxBubblewrap `--setenv` key `{a}` is not in the scrubbed allowlist"
                            )));
                        }
                        if a == "HOME" {
                            if b != "/tmp" {
                                return Err(AgentError::InvalidSandboxCommand(format!(
                                    "LinuxBubblewrap must set synthetic `HOME=/tmp`, got `{b}`"
                                )));
                            }
                            has_home_tmp = true;
                        }
                    }
                    _ => {}
                }
                i += 3;
            }
            other => {
                return Err(AgentError::InvalidSandboxCommand(format!(
                    "unrecognized or unsupported LinuxBubblewrap flag `{other}` before `--`"
                )));
            }
        }
    }

    if matches!(policy, SandboxNetworkPolicy::DenyAll) && !has_unshare_net {
        return Err(AgentError::InvalidSandboxCommand(
            "LinuxBubblewrap args must include `--unshare-net` before `--`".to_string(),
        ));
    }
    if !has_new_session {
        return Err(AgentError::InvalidSandboxCommand(
            "LinuxBubblewrap args must include `--new-session` before `--`".to_string(),
        ));
    }
    if !has_die_with_parent {
        return Err(AgentError::InvalidSandboxCommand(
            "LinuxBubblewrap args must include `--die-with-parent` before `--`".to_string(),
        ));
    }
    if !has_clearenv {
        return Err(AgentError::InvalidSandboxCommand(
            "LinuxBubblewrap args must include `--clearenv` before `--`".to_string(),
        ));
    }
    if !has_proc || !has_dev || !has_tmpfs_tmp {
        return Err(AgentError::InvalidSandboxCommand(
            "LinuxBubblewrap args must mount `--proc /proc`, `--dev /dev`, and `--tmpfs /tmp`"
                .to_string(),
        ));
    }
    if !has_home_tmp {
        return Err(AgentError::InvalidSandboxCommand(
            "LinuxBubblewrap args must set `--setenv HOME /tmp` before `--`".to_string(),
        ));
    }
    let Some(ws_idx) = workspace_bind_idx else {
        return Err(AgentError::InvalidWorktree {
            path: canonical_wt.to_string(),
            reason: format!(
                "LinuxBubblewrap args missing `--bind {canonical_wt} /workspace` before `--`"
            ),
        });
    };
    let Some(git_idx) = git_ro_bind_idx else {
        return Err(AgentError::InvalidSandboxCommand(format!(
            "LinuxBubblewrap args missing read-only `.git` bind for `{expected_git_host}`"
        )));
    };
    if git_idx <= ws_idx {
        return Err(AgentError::InvalidSandboxCommand(
            "LinuxBubblewrap `.git` read-only overlay must appear AFTER `--bind <worktree> /workspace`"
                .to_string(),
        ));
    }
    if !has_chdir_workspace {
        return Err(AgentError::InvalidSandboxCommand(
            "LinuxBubblewrap args must include `--chdir /workspace` before `--`".to_string(),
        ));
    }

    Ok(())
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
