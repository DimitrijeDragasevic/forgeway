//! RAII ephemeral service process launcher and loopback HTTP readiness prober.
//!
//! Spawns an optional local command inside a fork directory with a scrubbed
//! environment (`env_clear()` + minimal safe allowlist) and `kill_on_drop(true)`,
//! polls `http://127.0.0.1:<port><health_path>` until `200..=299` or timeout,
//! and cleanly terminates & reaps the child process when dropped.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use fw_protocol::ServiceSpec;
use http::Method;
use tokio::process::{Child, Command};

use crate::client::{send_outbound_http1, ParsedHttpOrigin};
use crate::WorkerError;

const DEFAULT_READINESS_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_HEALTH_POLL_INTERVAL: Duration = Duration::from_millis(40);
const MAX_HEALTH_PROBE_BODY_BYTES: usize = 64 * 1024;
const DEFAULT_SAFE_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin:/usr/local/bin";

/// Host environment variables safe to preserve across scrubbed child processes.
const SAFE_HOST_ENV_ALLOWLIST: &[&str] = &["PATH", "TMPDIR", "TZ", "LANG", "LC_ALL", "SYSTEMROOT"];

/// Dynamic-linker, runtime-injector, and shell startup hijack variables forbidden even in
/// explicit overrides, plus sandbox-critical variables (`PATH`, `HOME`, `FORGEWAY_FORK_DIR`).
const FORBIDDEN_ENV_OVERRIDES: &[&str] = &[
    "LD_PRELOAD",
    "LD_AUDIT",
    "LD_LIBRARY_PATH",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "DYLD_FALLBACK_LIBRARY_PATH",
    "DYLD_FRAMEWORK_PATH",
    "BASH_ENV",
    "ENV",
    "NODE_OPTIONS",
    "PYTHONPATH",
    "PYTHONSTARTUP",
    "PERL5OPT",
    "RUBYOPT",
    "JAVA_TOOL_OPTIONS",
    "_JAVA_OPTIONS",
    "GLIBC_TUNABLES",
    "GCONV_PATH",
    "PATH",
    "HOME",
    "FORGEWAY_FORK_DIR",
];

/// Launch configuration for [`ManagedServiceProcess`].
#[derive(Debug, Clone)]
pub struct ServiceLaunchSpec {
    pub name: String,
    pub program: Option<String>,
    pub args: Vec<String>,
    pub working_dir: PathBuf,
    pub port: u16,
    pub health_path: String,
    pub env: BTreeMap<String, String>,
    pub readiness_timeout: Duration,
    pub poll_interval: Duration,
}

impl ServiceLaunchSpec {
    /// Creates a launch spec that spawns `program` with `args` in `working_dir` and polls
    /// `http://127.0.0.1:<port><health_path>`.
    pub fn command<I, S>(
        name: impl Into<String>,
        program: impl Into<String>,
        args: I,
        working_dir: impl Into<PathBuf>,
        port: u16,
        health_path: impl Into<String>,
    ) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            name: name.into(),
            program: Some(program.into()),
            args: args.into_iter().map(Into::into).collect(),
            working_dir: working_dir.into(),
            port,
            health_path: health_path.into(),
            env: BTreeMap::new(),
            readiness_timeout: DEFAULT_READINESS_TIMEOUT,
            poll_interval: DEFAULT_HEALTH_POLL_INTERVAL,
        }
    }

    /// Creates a probe-only spec (`program = None`) that verifies health readiness on
    /// `http://127.0.0.1:<port><health_path>` without spawning a local process.
    pub fn probe_only(
        name: impl Into<String>,
        working_dir: impl Into<PathBuf>,
        port: u16,
        health_path: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            program: None,
            args: Vec::new(),
            working_dir: working_dir.into(),
            port,
            health_path: health_path.into(),
            env: BTreeMap::new(),
            readiness_timeout: DEFAULT_READINESS_TIMEOUT,
            poll_interval: DEFAULT_HEALTH_POLL_INTERVAL,
        }
    }

    /// Builds a [`ServiceLaunchSpec`] from a declarative [`ServiceSpec`] (`forgeway.toml`).
    pub fn from_service_spec(spec: &ServiceSpec, working_dir: impl Into<PathBuf>) -> Self {
        let (program, args) = parse_command_line(&spec.command);
        Self {
            name: spec.name.clone(),
            program,
            args,
            working_dir: working_dir.into(),
            port: spec.port,
            health_path: spec.health_path.clone(),
            env: spec.env.clone(),
            readiness_timeout: DEFAULT_READINESS_TIMEOUT,
            poll_interval: DEFAULT_HEALTH_POLL_INTERVAL,
        }
    }

    /// Appends or overrides a single environment variable for the child process.
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    /// Sets the maximum readiness wait duration.
    pub fn with_readiness_timeout(mut self, timeout: Duration) -> Self {
        self.readiness_timeout = timeout;
        self
    }

    /// Sets the interval between HTTP health check attempts.
    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }
}

/// RAII guard owning an optional ephemeral fork service process (`kill_on_drop(true)`)
/// verified healthy over loopback HTTP (`http://127.0.0.1:<port><health_path>`).
pub struct ManagedServiceProcess {
    name: String,
    port: u16,
    health_path: String,
    child: Option<Child>,
}

impl std::fmt::Debug for ManagedServiceProcess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManagedServiceProcess")
            .field("name", &self.name)
            .field("port", &self.port)
            .field("health_path", &self.health_path)
            .field("pid", &self.child.as_ref().and_then(Child::id))
            .finish()
    }
}

impl ManagedServiceProcess {
    /// Spawns the optional command configured in `spec` with a scrubbed environment and
    /// polls `http://127.0.0.1:<port><health_path>` until HTTP `200..=299` or timeout.
    pub async fn spawn_and_wait_ready(spec: ServiceLaunchSpec) -> Result<Self, WorkerError> {
        if spec.port == 0 {
            return Err(WorkerError::InvalidConfig(
                "service port must be non-zero".to_string(),
            ));
        }

        let health_path = normalize_health_path(&spec.health_path);
        let command_label = match &spec.program {
            Some(prog) if spec.args.is_empty() => prog.clone(),
            Some(prog) => format!("{prog} {}", spec.args.join(" ")),
            None => format!("probe-only({})", spec.name),
        };

        let child = if let Some(ref program) = spec.program {
            let trimmed_prog = program.trim();
            if trimmed_prog.is_empty() {
                None
            } else {
                if !spec.working_dir.exists() || !spec.working_dir.is_dir() {
                    return Err(WorkerError::ProcessSpawn {
                        command: command_label,
                        reason: format!(
                            "working directory `{}` does not exist or is not a directory",
                            spec.working_dir.display()
                        ),
                    });
                }

                let mut cmd = Command::new(trimmed_prog);
                cmd.args(&spec.args);
                cmd.current_dir(&spec.working_dir);
                cmd.stdin(Stdio::null());
                cmd.stdout(Stdio::null());
                cmd.stderr(Stdio::null());
                cmd.kill_on_drop(true);
                #[cfg(unix)]
                cmd.process_group(0);
                apply_scrubbed_environment(&mut cmd, &spec.working_dir, spec.port, &spec.env);

                let spawned = cmd.spawn().map_err(|e| WorkerError::ProcessSpawn {
                    command: command_label.clone(),
                    reason: e.to_string(),
                })?;
                Some(spawned)
            }
        } else {
            None
        };

        let mut guard = Self {
            name: spec.name,
            port: spec.port,
            health_path,
            child,
        };

        if let Err(err) = guard
            .wait_for_health_ready(&command_label, spec.readiness_timeout, spec.poll_interval)
            .await
        {
            let _ = guard.shutdown().await;
            return Err(err);
        }

        Ok(guard)
    }

    /// Convenience launcher from a [`ServiceSpec`] and fork working directory.
    pub async fn from_service_spec(
        spec: &ServiceSpec,
        working_dir: impl AsRef<Path>,
        readiness_timeout: Duration,
    ) -> Result<Self, WorkerError> {
        let launch_spec = ServiceLaunchSpec::from_service_spec(spec, working_dir.as_ref())
            .with_readiness_timeout(readiness_timeout);
        Self::spawn_and_wait_ready(launch_spec).await
    }

    /// Returns the service's logical name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the bound loopback port.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Returns the normalized health-check path (guaranteed leading `/`).
    pub fn health_path(&self) -> &str {
        &self.health_path
    }

    /// Returns the loopback HTTP origin (`http://127.0.0.1:<port>`).
    pub fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Returns the full loopback health probe URL (`http://127.0.0.1:<port><health_path>`).
    pub fn health_url(&self) -> String {
        format!("http://127.0.0.1:{}{}", self.port, self.health_path)
    }

    /// Returns the OS process ID if a local child process is currently managed.
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().and_then(Child::id)
    }

    /// Explicitly kills the managed child process group and reaps the child process (if any).
    pub async fn shutdown(&mut self) -> Result<(), WorkerError> {
        if let Some(mut child) = self.child.take() {
            kill_child_process_group(&child);
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        Ok(())
    }

    async fn wait_for_health_ready(
        &mut self,
        command_label: &str,
        timeout: Duration,
        poll_interval: Duration,
    ) -> Result<(), WorkerError> {
        let origin_str = self.origin();
        let origin = ParsedHttpOrigin::parse(&origin_str)?;
        let health_url = self.health_url();
        let started = Instant::now();
        let deadline = started + timeout;
        let effective_poll = poll_interval.max(Duration::from_millis(5));
        let mut last_error: String;

        loop {
            if let Some(ref mut child) = self.child {
                if let Some(status) = child.try_wait()? {
                    return Err(WorkerError::ProcessExitedEarly {
                        command: command_label.to_string(),
                        status: status.to_string(),
                    });
                }
            }

            let now = Instant::now();
            let remaining = deadline.saturating_duration_since(now);
            let probe_budget = remaining
                .min(Duration::from_millis(500))
                .max(Duration::from_millis(25));

            match tokio::time::timeout(
                probe_budget,
                send_outbound_http1(
                    &origin,
                    Method::GET,
                    &self.health_path,
                    None,
                    None,
                    MAX_HEALTH_PROBE_BODY_BYTES,
                ),
            )
            .await
            {
                Ok(Ok(resp)) if (200..=299).contains(&resp.status.as_u16()) => {
                    return Ok(());
                }
                Ok(Ok(resp)) => {
                    last_error = format!("HTTP {}", resp.status.as_u16());
                }
                Ok(Err(err)) => {
                    last_error = err.to_string();
                }
                Err(_) => {
                    last_error = format!("probe timed out after {}ms", probe_budget.as_millis());
                }
            }

            if let Some(ref mut child) = self.child {
                if let Some(status) = child.try_wait()? {
                    return Err(WorkerError::ProcessExitedEarly {
                        command: command_label.to_string(),
                        status: status.to_string(),
                    });
                }
            }

            let after_probe = Instant::now();
            if after_probe >= deadline {
                return Err(WorkerError::HealthCheckTimeout {
                    url: health_url,
                    timeout_ms: timeout.as_millis() as u64,
                    last_error,
                });
            }

            let sleep_for = effective_poll.min(deadline.saturating_duration_since(after_probe));
            tokio::time::sleep(sleep_for).await;
        }
    }
}

impl Drop for ManagedServiceProcess {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            kill_child_process_group(&child);
            let _ = child.start_kill();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let _ = child.wait().await;
                });
            }
        }
    }
}

fn kill_child_process_group(child: &Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        if let Ok(pgid) = libc::pid_t::try_from(pid) {
            if pgid > 0 {
                // SAFETY: `child` was spawned into its own process group (`process_group(0)`),
                // so `killpg(pgid, SIGKILL)` terminates only that child and its descendants.
                unsafe {
                    let _ = libc::killpg(pgid, libc::SIGKILL);
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = child;
}

fn apply_scrubbed_environment(
    cmd: &mut Command,
    working_dir: &Path,
    port: u16,
    explicit_env: &BTreeMap<String, String>,
) {
    cmd.env_clear();

    let mut has_path = false;
    for key in SAFE_HOST_ENV_ALLOWLIST {
        if let Some(val) = std::env::var_os(key) {
            if *key == "PATH" {
                has_path = true;
            }
            cmd.env(key, val);
        }
    }
    if !has_path {
        cmd.env("PATH", DEFAULT_SAFE_PATH);
    }

    cmd.env("HOME", working_dir);
    cmd.env("FORGEWAY_FORK_DIR", working_dir);
    cmd.env("PORT", port.to_string());

    for (key, val) in explicit_env {
        let trimmed = key.trim();
        if trimmed.is_empty()
            || trimmed.contains('=')
            || trimmed.contains('\0')
            || val.contains('\0')
        {
            continue;
        }
        let forbidden = FORBIDDEN_ENV_OVERRIDES
            .iter()
            .any(|blocked| trimmed.eq_ignore_ascii_case(blocked));
        if forbidden {
            continue;
        }
        cmd.env(trimmed, val);
    }
}

fn normalize_health_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "/healthz".to_string()
    } else if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    }
}

fn parse_command_line(raw: &str) -> (Option<String>, Vec<String>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (None, Vec::new());
    }

    let has_shell_operators = trimmed.chars().any(|c| {
        matches!(
            c,
            '|' | '&' | ';' | '<' | '>' | '$' | '`' | '(' | ')' | '\n'
        )
    });

    if has_shell_operators {
        #[cfg(unix)]
        {
            let exec_cmd = if trimmed.starts_with("exec ") {
                trimmed.to_string()
            } else {
                format!("exec {trimmed}")
            };
            return (
                Some("/bin/sh".to_string()),
                vec!["-c".to_string(), exec_cmd],
            );
        }
        #[cfg(not(unix))]
        {
            return (
                Some("cmd".to_string()),
                vec!["/C".to_string(), trimmed.to_string()],
            );
        }
    }

    let tokens = split_simple_words(trimmed);
    let mut iter = tokens.into_iter();
    let Some(program) = iter.next() else {
        return (None, Vec::new());
    };
    (Some(program), iter.collect())
}

fn split_simple_words(input: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    for ch in input.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' if !in_single => {
                escaped = true;
            }
            '\'' if !in_double => {
                in_single = !in_single;
            }
            '"' if !in_single => {
                in_double = !in_double;
            }
            c if c.is_whitespace() && !in_single && !in_double => {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
            }
            other => {
                current.push(other);
            }
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}
