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

    let mut env_map = spec.env.clone();
    prepare_go_criu_env(&mut env_map);
    let env_pairs: Vec<(String, String)> = env_map.into_iter().collect();

    #[cfg(target_os = "linux")]
    let mut cmd = if let Some(netns) = &spec.netns_name {
        let mut c = crate::isolation::privileged_command("ip");
        c.args(["netns", "exec", netns]);
        if !crate::isolation::is_effective_root() {
            if let Ok(user) = std::env::var("USER") {
                if !user.is_empty() && user != "root" {
                    c.args(["sudo", "-n", "-u", &user]);
                }
            }
        }
        c.arg("env");
        for (k, v) in &env_pairs {
            c.arg(format!("{k}={v}"));
        }
        c.args(["sh", "-c", &spec.command]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", &spec.command]);
        for (k, v) in &env_pairs {
            c.env(k, v);
        }
        c
    };

    #[cfg(target_os = "macos")]
    let mut cmd = if let Some(sb) = &spec.seatbelt_profile {
        let mut c = Command::new("/usr/bin/sandbox-exec");
        c.arg("-f").arg(sb).args(["sh", "-c", &spec.command]);
        for (k, v) in &env_pairs {
            c.env(k, v);
        }
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", &spec.command]);
        for (k, v) in &env_pairs {
            c.env(k, v);
        }
        c
    };

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let mut cmd = {
        let mut c = Command::new("sh");
        c.args(["-c", &spec.command]);
        for (k, v) in &env_pairs {
            c.env(k, v);
        }
        c
    };

    cmd.current_dir(&spec.working_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));

    let child = cmd.spawn().map_err(|e| ForkError::ComputeFork {
        backend: "process",
        reason: format!(
            "failed to spawn forked service `{}`: {e}",
            spec.service_name
        ),
    })?;

    Ok(LaunchedService {
        pid: child.id(),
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

    drv.dump_process(source_pid, &images_dir, true).await?;
    drv.restore_process(&images_dir, true).await?;

    Ok(LaunchedService {
        pid: source_pid,
        port: spec.port,
        url: format!("http://127.0.0.1:{}", spec.port),
        compute_mode: ForkComputeMode::Criu,
    })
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

/// Stops a process (and its children on Linux/macOS) with SIGTERM, escalating to SIGKILL.
pub fn stop_pid_gracefully(pid: u32) {
    if pid == 0 {
        return;
    }
    #[cfg(unix)]
    {
        let pid_s = pid.to_string();
        // Best-effort stop child processes first (e.g. `sh -c node ...` or `sudo ip netns exec`).
        let _ = Command::new("pkill")
            .args(["-TERM", "-P", &pid_s])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = Command::new("kill")
            .args(["-TERM", &pid_s])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        #[cfg(target_os = "linux")]
        {
            let _ = crate::isolation::privileged_command("pkill")
                .args(["-TERM", "-P", &pid_s])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = crate::isolation::privileged_command("kill")
                .args(["-TERM", &pid_s])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        for _ in 0..20 {
            if !is_pid_alive(pid) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = Command::new("pkill")
            .args(["-KILL", "-P", &pid_s])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = Command::new("kill")
            .args(["-KILL", &pid_s])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        #[cfg(target_os = "linux")]
        {
            let _ = crate::isolation::privileged_command("pkill")
                .args(["-KILL", "-P", &pid_s])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = crate::isolation::privileged_command("kill")
                .args(["-KILL", &pid_s])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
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
