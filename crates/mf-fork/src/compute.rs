//! Compute fork launcher: resolves `[app]` + compose files, supervises isolated
//! service processes (`process`, `criu`, `firecracker`), verifies HTTP readiness
//! with single-retry stale-connection recovery, and handles full process teardown.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use mf_protocol::{ForkComputeMode, MakefastConfig};
use serde_yaml_ng::Value as YamlValue;

use crate::live_db::connect_with_fork_retry_async;
use crate::microvm::{prepare_go_criu_env, CriuCheckpointDriver};
use crate::ForkError;

/// Resolved application runtime parameters extracted from `makefast.toml` `[app]`
/// and its referenced `compose_file`.
#[derive(Debug, Clone, Default)]
pub struct ResolvedAppRuntime {
    pub service_name: String,
    pub service_port: Option<u16>,
    pub service_env: BTreeMap<String, String>,
    pub database_name: Option<String>,
    pub database_engine: Option<String>,
    pub postgres_user: String,
    pub postgres_password: Option<String>,
    pub postgres_db: String,
}

/// Parameters to start or restore a service inside a fork's sealed network.
#[derive(Debug, Clone)]
pub struct ComputeLaunchSpec {
    pub fork_id: String,
    pub service_name: String,
    pub compute_mode: ForkComputeMode,
    pub command: String,
    pub working_dir: PathBuf,
    pub port: u16,
    pub health_path: String,
    pub env: BTreeMap<String, String>,
    pub netns_name: Option<String>,
    pub seatbelt_profile: Option<PathBuf>,
    /// When `false` (default), launching a fork service without a sealed network
    /// namespace (Linux) or Seatbelt profile (macOS) fails closed.
    pub allow_unsealed: bool,
    pub source_pid: Option<u32>,
    pub criu_images_dir: Option<PathBuf>,
    pub log_path: PathBuf,
}

/// Launched service runtime handle.
#[derive(Debug, Clone)]
pub struct LaunchedService {
    pub pid: u32,
    pub port: u16,
    pub url: String,
    pub compute_mode: ForkComputeMode,
}

/// Allocates an ephemeral unused TCP port on `127.0.0.1`.
pub fn allocate_free_loopback_port() -> Result<u16, ForkError> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(ForkError::Io)?;
    Ok(listener.local_addr().map_err(ForkError::Io)?.port())
}

/// Resolves service/database runtime hints from `makefast.toml`'s `[app]` section
/// and any referenced Docker Compose file.
pub fn resolve_app_runtime(repo_root: &Path, config: &MakefastConfig) -> ResolvedAppRuntime {
    let mut out = ResolvedAppRuntime {
        service_name: config
            .app
            .services
            .first()
            .map(|s| s.name.clone())
            .unwrap_or_else(|| config.project.name.clone()),
        postgres_user: "postgres".to_string(),
        postgres_db: "postgres".to_string(),
        ..Default::default()
    };

    if let Some(db) = config.app.databases.first() {
        out.database_name = Some(db.name.clone());
        out.database_engine = Some(db.engine.clone());
        if let Some(compose_rel) = &db.compose_file {
            if let Ok(doc) = load_yaml(repo_root.join(compose_rel)) {
                let svc_key = db.compose_service.as_deref().unwrap_or(&db.name);
                if let Some(env_map) = extract_compose_env(&doc, svc_key) {
                    if let Some(u) = env_map.get("POSTGRES_USER") {
                        out.postgres_user = u.clone();
                    }
                    if let Some(p) = env_map.get("POSTGRES_PASSWORD") {
                        out.postgres_password = Some(p.clone());
                    }
                    if let Some(d) = env_map.get("POSTGRES_DB") {
                        out.postgres_db = d.clone();
                    }
                }
            }
        }
    }

    if let Some(svc) = config.app.services.first() {
        if let Some(compose_rel) = &svc.compose_file {
            if let Ok(doc) = load_yaml(repo_root.join(compose_rel)) {
                let svc_key = svc.compose_service.as_deref().unwrap_or(&svc.name);
                if let Some(env_map) = extract_compose_env(&doc, svc_key) {
                    out.service_env = env_map;
                }
                if let Some(port) = extract_compose_first_port(&doc, svc_key) {
                    out.service_port = Some(port);
                }
            }
        }
    }

    out
}

/// Starts or restores the forked service according to `spec.compute_mode`.
pub async fn launch_fork_service(spec: &ComputeLaunchSpec) -> Result<LaunchedService, ForkError> {
    let effective_mode = match spec.compute_mode {
        ForkComputeMode::Auto => {
            if spec.source_pid.is_some() && CriuCheckpointDriver::discover().is_ok() {
                ForkComputeMode::Criu
            } else {
                ForkComputeMode::Process
            }
        }
        other => other,
    };

    match effective_mode {
        ForkComputeMode::Criu => launch_via_criu(spec).await,
        ForkComputeMode::Firecracker => Err(ForkError::ComputeFork {
            backend: "firecracker",
            reason: "Firecracker compute mode requires a snapshot bundle (`--firecracker-snapshot` / `makefast fork firecracker-restore`) and `/dev/kvm`"
                .to_string(),
        }),
        ForkComputeMode::Cluster => Err(ForkError::ComputeFork {
            backend: "cluster",
            reason: "use `create_cluster_fork` for Kubernetes cluster forks".to_string(),
        }),
        ForkComputeMode::Process | ForkComputeMode::Auto => launch_isolated_process(spec),
    }
}

const SAFE_BASELINE_PATH: &str = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";

/// Resolves a real non-zero `(uid, gid)` for executing isolated fork workloads.
/// Fails closed if the current process has UID 0 or GID 0 and no valid non-zero
/// `SUDO_UID`/`SUDO_GID` pair is present, preventing workloads from silently
/// running as root inside a network namespace.
pub fn resolve_non_root_uid_gid() -> Result<(u32, u32), ForkError> {
    #[cfg(unix)]
    {
        // SAFETY: `getuid` and `getgid` are async-signal-safe POSIX getters.
        let ruid = unsafe { libc::getuid() };
        let rgid = unsafe { libc::getgid() };
        if ruid != 0 && rgid != 0 {
            return Ok((ruid, rgid));
        }

        // If invoked via `sudo`, recover the invoking non-root numeric UID/GID
        // rather than trusting the spoofable `$USER` environment variable.
        let sudo_uid = std::env::var("SUDO_UID")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|&id| id != 0);
        let sudo_gid = std::env::var("SUDO_GID")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|&id| id != 0);
        if let (Some(uid), Some(gid)) = (sudo_uid, sudo_gid) {
            return Ok((uid, gid));
        }

        Err(ForkError::ComputeFork {
            backend: "process",
            reason: format!(
                "refusing to launch isolated workload as root (uid={ruid}, gid={rgid}); run as a non-root user"
            ),
        })
    }
    #[cfg(not(unix))]
    {
        Ok((1000, 1000))
    }
}

fn validate_env_key(key: &str) -> Result<(), ForkError> {
    if key.is_empty()
        || key.starts_with('-')
        || key.contains('=')
        || key.contains('\0')
        || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(ForkError::ComputeFork {
            backend: "process",
            reason: format!("invalid environment variable name `{key}`"),
        });
    }
    Ok(())
}

fn build_isolated_env(spec: &ComputeLaunchSpec) -> Result<BTreeMap<String, String>, ForkError> {
    let mut env_map = BTreeMap::new();

    // Start from an explicit minimal safe baseline so host secrets (AWS, OpenAI,
    // GitHub, DB credentials) are never inherited by forked services.
    let path_val = std::env::var("PATH")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| SAFE_BASELINE_PATH.to_string());
    env_map.insert("PATH".to_string(), path_val);
    for key in ["LANG", "LC_ALL", "TERM", "TZ"] {
        if let Ok(val) = std::env::var(key) {
            if !val.contains('\0') {
                env_map.insert(key.to_string(), val);
            }
        }
    }

    // If a macOS Seatbelt profile has a sibling private tmpdir, direct TMPDIR there.
    if let Some(sb) = &spec.seatbelt_profile {
        if let (Some(parent), Some(stem)) = (sb.parent(), sb.file_stem().and_then(|s| s.to_str())) {
            let private_tmp = parent.join(format!("tmp-{stem}"));
            if private_tmp.is_dir() {
                env_map.insert(
                    "TMPDIR".to_string(),
                    private_tmp.to_string_lossy().into_owned(),
                );
            }
        }
    }

    for (k, v) in &spec.env {
        validate_env_key(k)?;
        if v.contains('\0') {
            return Err(ForkError::ComputeFork {
                backend: "process",
                reason: format!("environment variable `{k}` contains NUL byte"),
            });
        }
        env_map.insert(k.clone(), v.clone());
    }
    prepare_go_criu_env(&mut env_map);
    Ok(env_map)
}

fn spawn_and_reap(mut cmd: Command, service_name: &str) -> Result<u32, ForkError> {
    let mut child = cmd.spawn().map_err(|e| ForkError::ComputeFork {
        backend: "process",
        reason: format!("failed to spawn forked service `{service_name}`: {e}"),
    })?;
    let pid = child.id();

    // Reap the child handle asynchronously so terminated services never accumulate
    // as zombie processes and `is_pid_alive` accurately observes process exit.
    let _ = std::thread::Builder::new()
        .name(format!("mf-reaper-{pid}"))
        .spawn(move || {
            let _ = child.wait();
        });

    Ok(pid)
}

fn launch_isolated_process(spec: &ComputeLaunchSpec) -> Result<LaunchedService, ForkError> {
    if let Some(parent) = spec.log_path.parent() {
        fs::create_dir_all(parent).map_err(|e| ForkError::io_at(parent, e))?;
    }
    let stdout_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&spec.log_path)
        .map_err(|e| ForkError::io_at(&spec.log_path, e))?;
    let stderr_file = stdout_file
        .try_clone()
        .map_err(|e| ForkError::io_at(&spec.log_path, e))?;

    let env_map = build_isolated_env(spec)?;
    let env_pairs: Vec<(String, String)> = env_map.into_iter().collect();

    #[cfg(target_os = "linux")]
    let mut cmd = if let Some(netns) = &spec.netns_name {
        let (uid, gid) = resolve_non_root_uid_gid()?;
        let env_file =
            write_private_shell_env_file(&spec.log_path, &spec.service_name, &env_pairs)?;
        let mut c = crate::isolation::privileged_command("ip");
        c.env_clear();
        c.env(
            "PATH",
            std::env::var_os("PATH").unwrap_or_else(|| SAFE_BASELINE_PATH.into()),
        );
        c.args([
            "netns",
            "exec",
            netns,
            "sudo",
            "-n",
            "-u",
            &format!("#{uid}"),
            "-g",
            &format!("#{gid}"),
            "--",
            "/bin/sh",
            "-c",
            "envf=\"$1\"; cmd=\"$2\"; set -a; . \"$envf\"; rm -f \"$envf\"; set +a; exec /bin/sh -c \"$cmd\"",
            "_",
            &env_file.to_string_lossy(),
            &spec.command,
        ]);
        c
    } else if spec.allow_unsealed {
        let _ = resolve_non_root_uid_gid()?;
        let mut c = Command::new("/bin/sh");
        c.env_clear();
        for (k, v) in &env_pairs {
            c.env(k, v);
        }
        c.args(["-c", &spec.command]);
        c
    } else {
        return Err(ForkError::ComputeFork {
            backend: "process",
            reason: "refusing to launch unisolated fork service without a sealed Linux network namespace (set allow_unsealed explicitly to opt out)".to_string(),
        });
    };

    #[cfg(target_os = "macos")]
    let mut cmd = if let Some(sb) = &spec.seatbelt_profile {
        let _ = resolve_non_root_uid_gid()?;
        let mut c = Command::new("/usr/bin/sandbox-exec");
        c.env_clear();
        for (k, v) in &env_pairs {
            c.env(k, v);
        }
        c.arg("-f").arg(sb).args(["/bin/sh", "-c", &spec.command]);
        c
    } else if spec.allow_unsealed {
        let _ = resolve_non_root_uid_gid()?;
        let mut c = Command::new("/bin/sh");
        c.env_clear();
        for (k, v) in &env_pairs {
            c.env(k, v);
        }
        c.args(["-c", &spec.command]);
        c
    } else {
        return Err(ForkError::ComputeFork {
            backend: "process",
            reason: "refusing to launch unisolated fork service without a sealed macOS Seatbelt profile (set allow_unsealed explicitly to opt out)".to_string(),
        });
    };

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let mut cmd = if spec.allow_unsealed {
        let mut c = Command::new("sh");
        c.env_clear();
        c.args(["-c", &spec.command]);
        for (k, v) in &env_pairs {
            c.env(k, v);
        }
        c
    } else {
        return Err(ForkError::ComputeFork {
            backend: "process",
            reason: "refusing to launch unisolated fork service on unsupported OS (set allow_unsealed explicitly to opt out)".to_string(),
        });
    };

    cmd.current_dir(&spec.working_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));

    let pid = spawn_and_reap(cmd, &spec.service_name)?;

    Ok(LaunchedService {
        pid,
        port: spec.port,
        url: format!("http://127.0.0.1:{}", spec.port),
        compute_mode: ForkComputeMode::Process,
    })
}

async fn launch_via_criu(spec: &ComputeLaunchSpec) -> Result<LaunchedService, ForkError> {
    let source_pid = spec.source_pid.ok_or_else(|| ForkError::ComputeFork {
        backend: "criu",
        reason: "CRIU compute mode requires `--source-pid <PID>` of a running process".to_string(),
    })?;
    let drv = CriuCheckpointDriver::discover().map_err(|_| ForkError::ComputeFork {
        backend: "criu",
        reason: "CRIU binary not found on PATH (install `criu` or select `--compute process`)"
            .to_string(),
    })?;
    let images_dir = spec
        .criu_images_dir
        .clone()
        .unwrap_or_else(|| spec.working_dir.join(".makefast").join("criu-images"));
    fs::create_dir_all(&images_dir).map_err(|e| ForkError::io_at(&images_dir, e))?;

    let pidfile = images_dir.join("restored.pid");
    let _ = fs::remove_file(&pidfile);

    drv.dump_process(source_pid, &images_dir, true).await?;
    drv.restore_process_with_pidfile(&images_dir, true, &pidfile)
        .await?;

    let restored_pid = parse_criu_restored_pid(&pidfile, source_pid)?;

    Ok(LaunchedService {
        pid: restored_pid,
        port: spec.port,
        url: format!("http://127.0.0.1:{}", spec.port),
        compute_mode: ForkComputeMode::Criu,
    })
}

/// Parses a CRIU `--pidfile` and refuses any PID that is missing, zero, or identical
/// to the live `source_pid` so fork teardown can NEVER signal the live production process.
pub fn parse_criu_restored_pid(pidfile: &Path, source_pid: u32) -> Result<u32, ForkError> {
    let raw = fs::read_to_string(pidfile).map_err(|e| ForkError::ComputeFork {
        backend: "criu",
        reason: format!(
            "CRIU restore did not produce restored PID file `{}`: {e}",
            pidfile.display()
        ),
    })?;
    let restored_pid: u32 = raw.trim().parse().map_err(|e| ForkError::ComputeFork {
        backend: "criu",
        reason: format!("invalid restored PID `{}` in pidfile: {e}", raw.trim()),
    })?;
    if restored_pid == 0 || restored_pid == source_pid {
        return Err(ForkError::ComputeFork {
            backend: "criu",
            reason: format!(
                "refusing to track CRIU restored PID {restored_pid} because it is zero or matches live source_pid {source_pid}"
            ),
        });
    }
    Ok(restored_pid)
}

/// Waits for an HTTP endpoint (`<base_url><health_path>`) to respond with a 2xx/3xx status,
/// retrying post-fork stale-connection resets transparently.
pub async fn wait_for_http_health(
    base_url: &str,
    health_path: &str,
    timeout: Duration,
) -> Result<(), ForkError> {
    let url = format!(
        "{}/{}",
        base_url.trim_end_matches('/'),
        health_path.trim_start_matches('/')
    );
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .map_err(|e| ForkError::ComputeFork {
            backend: "http-health",
            reason: e.to_string(),
        })?;

    let deadline = Instant::now() + timeout;
    let mut last_err = String::from("timed out waiting for HTTP readiness");
    while Instant::now() < deadline {
        let attempt = connect_with_fork_retry_async(|| async {
            let resp = client.get(&url).send().await.map_err(|e| e.to_string())?;
            if resp.status().is_success() || resp.status().is_redirection() {
                Ok(())
            } else {
                Err(format!("HTTP {}", resp.status().as_u16()))
            }
        })
        .await;

        match attempt {
            Ok(_) => return Ok(()),
            Err(err) => {
                last_err = err;
                tokio::time::sleep(Duration::from_millis(120)).await;
            }
        }
    }

    Err(ForkError::ComputeFork {
        backend: "http-health",
        reason: format!("service health check `{url}` failed after {timeout:?}: {last_err}"),
    })
}

/// Sends a single HTTP GET request with automatic 1-time retry on post-fork stale
/// database/TCP connection resets (e.g. connection reset by peer or transient 500 on first hit).
pub async fn http_get_with_fork_retry(url: &str) -> Result<(u16, String), ForkError> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| ForkError::ComputeFork {
            backend: "http-retry",
            reason: e.to_string(),
        })?;

    let outcome = connect_with_fork_retry_async(|| async {
        let resp = client.get(url).send().await.map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let body = resp.text().await.map_err(|e| e.to_string())?;
        if status >= 500 && body.to_ascii_lowercase().contains("connection") {
            return Err(format!("connection reset (HTTP {status}): {body}"));
        }
        Ok((status, body))
    })
    .await
    .map_err(|reason| ForkError::ComputeFork {
        backend: "http-retry",
        reason,
    })?;

    Ok(outcome.connection)
}

/// Checks whether a Unix process ID is currently alive (non-zombie), even when owned
/// by another UID such as `postgres` or `root` on Linux.
pub fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        let stat_path = format!("/proc/{pid}/stat");
        if let Ok(raw) = fs::read_to_string(&stat_path) {
            if let Some(after_comm) = raw.rfind(')') {
                let state = raw[after_comm + 1..].trim_start().chars().next();
                return !matches!(state, Some('Z' | 'X'));
            }
            return true;
        }
        false
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

#[cfg(unix)]
fn collect_descendant_pids(root_pid: u32) -> Vec<u32> {
    #[cfg(target_os = "linux")]
    {
        let mut children_by_ppid: std::collections::HashMap<u32, Vec<u32>> =
            std::collections::HashMap::new();
        if let Ok(entries) = fs::read_dir("/proc") {
            for entry in entries.flatten() {
                let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                    continue;
                };
                let stat_path = format!("/proc/{pid}/stat");
                let Ok(raw) = fs::read_to_string(&stat_path) else {
                    continue;
                };
                let Some(after_comm) = raw.rfind(')') else {
                    continue;
                };
                let mut fields = raw[after_comm + 1..].split_whitespace();
                let _state = fields.next();
                if let Some(ppid) = fields.next().and_then(|s| s.parse::<u32>().ok()) {
                    children_by_ppid.entry(ppid).or_default().push(pid);
                }
            }
        }
        let mut descendants = Vec::new();
        let mut queue = std::collections::VecDeque::from([root_pid]);
        while let Some(cur) = queue.pop_front() {
            if let Some(kids) = children_by_ppid.get(&cur) {
                for &kid in kids {
                    if kid != root_pid && !descendants.contains(&kid) {
                        descendants.push(kid);
                        queue.push_back(kid);
                    }
                }
            }
        }
        // Reverse so deepest leaf children (e.g. `node` under `sudo -> ip -> sudo -> sh`)
        // are signaled before their wrapper parents.
        descendants.reverse();
        descendants
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut descendants = Vec::new();
        let mut queue = std::collections::VecDeque::from([root_pid]);
        while let Some(cur) = queue.pop_front() {
            let Ok(out) = Command::new("pgrep")
                .args(["-P", &cur.to_string()])
                .output()
            else {
                continue;
            };
            if !out.status.success() {
                continue;
            }
            for tok in String::from_utf8_lossy(&out.stdout).split_whitespace() {
                if let Ok(kid) = tok.parse::<u32>() {
                    if kid != root_pid && !descendants.contains(&kid) {
                        descendants.push(kid);
                        queue.push_back(kid);
                    }
                }
            }
        }
        descendants.reverse();
        descendants
    }
}

#[cfg(target_os = "linux")]
fn write_private_shell_env_file(
    log_path: &Path,
    service_name: &str,
    env_pairs: &[(String, String)],
) -> Result<PathBuf, ForkError> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let parent = log_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("/tmp"));
    fs::create_dir_all(parent).map_err(|e| ForkError::io_at(parent, e))?;
    let safe_svc: String = service_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let env_path = parent.join(format!(
        ".mf-env-{safe_svc}-{}-{nonce}.sh",
        std::process::id()
    ));
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&env_path)
        .map_err(|e| ForkError::io_at(&env_path, e))?;
    for (k, v) in env_pairs {
        let escaped = v.replace('\'', "'\"'\"'");
        writeln!(f, "{k}='{escaped}'").map_err(|e| ForkError::io_at(&env_path, e))?;
    }
    Ok(env_path)
}

/// Captures a stable OS process start-time identity token for `pid` so teardown can detect
/// PID reuse before sending signals (especially via privileged root `kill`).
pub fn capture_pid_identity(pid: u32) -> Option<String> {
    if pid == 0 || pid == 1 {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let rparen = stat.rfind(')')?;
        let after = stat.get(rparen + 2..)?;
        // After `comm)`, field 3 is index 0, so starttime (field 22) is index 19.
        let starttime = after.split_whitespace().nth(19)?;
        if starttime.is_empty() || !starttime.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        Some(format!("linux-start:{starttime}"))
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let out = Command::new("/bin/ps")
            .args(["-o", "lstart=", "-p", &pid.to_string()])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let lstart = String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if lstart.is_empty() {
            return None;
        }
        Some(format!("unix-lstart:{lstart}"))
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        None
    }
}

#[cfg(unix)]
fn signal_pid_best_effort(pid: u32, sig: &str, allow_privileged_kill: bool) {
    let pid_s = pid.to_string();
    let status = Command::new("kill")
        .args([sig, &pid_s])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    #[cfg(target_os = "linux")]
    {
        let unpriv_ok = status.as_ref().is_ok_and(|s| s.success());
        if !unpriv_ok && allow_privileged_kill {
            let _ = crate::isolation::privileged_command("kill")
                .args([sig, &pid_s])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (status, allow_privileged_kill);
    }
}

/// Stops a process and its entire descendant tree on Linux/macOS with SIGTERM, escalating to SIGKILL.
///
/// When `expected_identity` is `Some(...)`, verifies the process's OS start-time identity matches
/// before sending any signals (preventing PID-reuse kills of unrelated host processes). Privileged
/// root `sudo -n kill` on Linux is ONLY permitted when `expected_identity` matched.
pub fn stop_pid_gracefully_checked(pid: u32, expected_identity: Option<&str>) {
    if pid == 0 || pid == 1 || pid == std::process::id() {
        return;
    }
    #[cfg(unix)]
    {
        let verified_identity = if let Some(expected) = expected_identity {
            match capture_pid_identity(pid) {
                Some(ref current) if current == expected => true,
                other => {
                    eprintln!(
                        "warning: refusing to kill PID {pid} because process identity changed (expected `{expected}`, got `{other:?}`)"
                    );
                    return;
                }
            }
        } else {
            false
        };

        // Snapshot the full multi-level descendant tree before signaling so grandchildren
        // (e.g. `sudo -> ip netns exec -> sudo -u -> sh -> node`) cannot escape via reparenting.
        let mut targets = collect_descendant_pids(pid);
        targets.push(pid);
        let target_identities: BTreeMap<u32, Option<String>> = targets
            .iter()
            .map(|&tpid| (tpid, capture_pid_identity(tpid)))
            .collect();

        for &tpid in &targets {
            if tpid == 0 || tpid == 1 || tpid == std::process::id() {
                continue;
            }
            if let Some(Some(recorded)) = target_identities.get(&tpid) {
                if capture_pid_identity(tpid).as_deref() != Some(recorded.as_str()) {
                    continue;
                }
            }
            signal_pid_best_effort(tpid, "-TERM", verified_identity);
        }
        for _ in 0..20 {
            let any_still_ours = targets.iter().any(|&tpid| {
                is_pid_alive(tpid)
                    && match target_identities.get(&tpid).and_then(Option::as_deref) {
                        Some(rec) => capture_pid_identity(tpid).as_deref() == Some(rec),
                        None => true,
                    }
            });
            if !any_still_ours {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }

        // Re-verify root identity before collecting any newly spawned descendants or escalating to SIGKILL.
        if let Some(expected) = expected_identity {
            if capture_pid_identity(pid).as_deref() == Some(expected) {
                for extra in collect_descendant_pids(pid) {
                    if !targets.contains(&extra) {
                        targets.insert(0, extra);
                    }
                }
            }
        }
        for &tpid in &targets {
            if tpid == 0 || tpid == 1 || tpid == std::process::id() {
                continue;
            }
            if let Some(Some(recorded)) = target_identities.get(&tpid) {
                if capture_pid_identity(tpid).as_deref() != Some(recorded.as_str()) {
                    continue;
                }
            }
            if is_pid_alive(tpid) {
                signal_pid_best_effort(tpid, "-KILL", verified_identity);
            }
        }
    }
}

/// Stops a process and its descendant tree with SIGTERM, escalating to SIGKILL (unprivileged only).
pub fn stop_pid_gracefully(pid: u32) {
    stop_pid_gracefully_checked(pid, None);
}

fn load_yaml(path: PathBuf) -> Result<YamlValue, ForkError> {
    let raw = fs::read_to_string(&path).map_err(|e| ForkError::io_at(&path, e))?;
    serde_yaml_ng::from_str(&raw).map_err(|e| ForkError::ComputeFork {
        backend: "compose",
        reason: format!("failed parsing `{}`: {e}", path.display()),
    })
}

fn extract_compose_env(doc: &YamlValue, service_key: &str) -> Option<BTreeMap<String, String>> {
    let svc = doc.get("services")?.get(service_key)?;
    let env = svc.get("environment")?;
    let mut map = BTreeMap::new();
    if let Some(mapping) = env.as_mapping() {
        for (k, v) in mapping {
            if let Some(ks) = k.as_str() {
                let vs = match v {
                    YamlValue::String(s) => s.clone(),
                    YamlValue::Number(n) => n.to_string(),
                    YamlValue::Bool(b) => b.to_string(),
                    _ => continue,
                };
                map.insert(ks.to_string(), vs);
            }
        }
    } else if let Some(seq) = env.as_sequence() {
        for item in seq {
            if let Some(entry) = item.as_str() {
                if let Some((k, v)) = entry.split_once('=') {
                    map.insert(k.trim().to_string(), v.trim().to_string());
                }
            }
        }
    }
    Some(map)
}

fn extract_compose_first_port(doc: &YamlValue, service_key: &str) -> Option<u16> {
    let ports = doc
        .get("services")?
        .get(service_key)?
        .get("ports")?
        .as_sequence()?;
    for item in ports {
        if let Some(s) = item.as_str() {
            let last = s.rsplit(':').next()?.split('/').next()?;
            if let Ok(p) = last.parse::<u16>() {
                return Some(p);
            }
        } else if let Some(n) = item.as_u64() {
            return u16::try_from(n).ok();
        }
    }
    None
}
