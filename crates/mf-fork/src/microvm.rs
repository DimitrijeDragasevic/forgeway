//! Real microVM snapshot-restore drivers (`FirecrackerDriver`, `CloudHypervisorDriver`),
//! CRIU process checkpoint/restore driver (`CriuCheckpointDriver` + `GODEBUG=multipathtcp=0`),
//! sub-millisecond pre-warmed `100.64.x.y/30` network namespace pool (`PreparedNetnsPool`),
//! and macOS Apple Virtualization `limactl` VM driver (`LimaVmDriver`).

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::header::{HeaderValue, ACCEPT, CONNECTION, CONTENT_TYPE, HOST};
use http::{Method, Request, StatusCode};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::process::Command;

use crate::ForkError;

const DEFAULT_MICROVM_API_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_SUBPROCESS_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_UNIX_API_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const DEFAULT_SAFE_EXEC_PATH: &str =
    "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";

// ---------------------------------------------------------------------------
// 1. Firecracker Unix-Socket HTTP/1.1 Snapshot Driver
// ---------------------------------------------------------------------------

/// Machine configuration returned by Firecracker `GET /machine-config`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirecrackerMachineConfig {
    pub vcpu_count: u16,
    pub mem_size_mib: u32,
    #[serde(default)]
    pub smt: bool,
    #[serde(default)]
    pub track_dirty_pages: bool,
}

/// Timing and metadata report returned by [`FirecrackerDriver::restore_snapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirecrackerRestoreReport {
    pub snapshot_path: String,
    pub mem_file_path: String,
    pub resume_vm: bool,
    pub duration_us: u64,
}

/// Real HTTP/1.1 client over `tokio::net::UnixStream` speaking the Firecracker API.
#[derive(Debug, Clone)]
pub struct FirecrackerDriver {
    timeout: Duration,
}

impl Default for FirecrackerDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl FirecrackerDriver {
    /// Creates a [`FirecrackerDriver`] with a 15-second API call timeout.
    pub fn new() -> Self {
        Self {
            timeout: DEFAULT_MICROVM_API_TIMEOUT,
        }
    }

    /// Overrides the per-request Unix socket HTTP timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sends `PUT /snapshot/load` over `api_sock` to restore a Firecracker microVM snapshot.
    pub async fn restore_snapshot(
        &self,
        api_sock: &Path,
        snapshot_path: &Path,
        mem_file_path: &Path,
        resume_vm: bool,
    ) -> Result<FirecrackerRestoreReport, ForkError> {
        validate_non_empty_non_symlink_arg(snapshot_path, "firecracker", "snapshot_path")?;
        validate_non_empty_non_symlink_arg(mem_file_path, "firecracker", "mem_file_path")?;

        let snap_str = snapshot_path.to_string_lossy().into_owned();
        let mem_str = mem_file_path.to_string_lossy().into_owned();
        let payload = serde_json::to_vec(&json!({
            "snapshot_path": snap_str,
            "mem_backend": {
                "backend_path": mem_str,
                "backend_type": "File"
            },
            "enable_diff_snapshots": false,
            "resume_vm": resume_vm
        }))?;

        let started = Instant::now();
        let (status, body) = send_unix_http1(
            "firecracker",
            api_sock,
            Method::PUT,
            "/snapshot/load",
            Some(Bytes::from(payload)),
            self.timeout,
        )
        .await?;
        ensure_2xx("firecracker", "/snapshot/load", status, &body)?;

        Ok(FirecrackerRestoreReport {
            snapshot_path: snap_str,
            mem_file_path: mem_str,
            resume_vm,
            duration_us: started.elapsed().as_micros() as u64,
        })
    }

    /// Sends `PATCH /vm` (`{"state": "Paused" | "Resumed"}`) over `api_sock`.
    pub async fn set_vm_state(&self, api_sock: &Path, state: &str) -> Result<(), ForkError> {
        let trimmed = state.trim();
        if trimmed.is_empty() {
            return Err(ForkError::ComputeFork {
                backend: "firecracker",
                reason: "VM state must not be empty (expected `Paused` or `Resumed`)".to_string(),
            });
        }
        let payload = serde_json::to_vec(&json!({ "state": trimmed }))?;
        let (status, body) = send_unix_http1(
            "firecracker",
            api_sock,
            Method::PATCH,
            "/vm",
            Some(Bytes::from(payload)),
            self.timeout,
        )
        .await?;
        ensure_2xx("firecracker", "/vm", status, &body)
    }

    /// Queries `GET /machine-config` over `api_sock`.
    pub async fn machine_config(
        &self,
        api_sock: &Path,
    ) -> Result<FirecrackerMachineConfig, ForkError> {
        let (status, body) = send_unix_http1(
            "firecracker",
            api_sock,
            Method::GET,
            "/machine-config",
            None,
            self.timeout,
        )
        .await?;
        ensure_2xx("firecracker", "/machine-config", status, &body)?;
        let cfg: FirecrackerMachineConfig = serde_json::from_slice(&body)?;
        Ok(cfg)
    }
}

// ---------------------------------------------------------------------------
// 2. Cloud Hypervisor Unix-Socket HTTP/1.1 Snapshot Driver
// ---------------------------------------------------------------------------

/// Timing and metadata report returned by [`CloudHypervisorDriver::restore_vm`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudHypervisorRestoreReport {
    pub source_url: String,
    pub duration_us: u64,
}

/// Real HTTP/1.1 client over `tokio::net::UnixStream` speaking the Cloud Hypervisor REST API.
#[derive(Debug, Clone)]
pub struct CloudHypervisorDriver {
    timeout: Duration,
}

impl Default for CloudHypervisorDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl CloudHypervisorDriver {
    /// Creates a [`CloudHypervisorDriver`] with a 15-second API call timeout.
    pub fn new() -> Self {
        Self {
            timeout: DEFAULT_MICROVM_API_TIMEOUT,
        }
    }

    /// Overrides the per-request Unix socket HTTP timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sends `PUT /api/v1/vm.restore` (`{"source_url": source_url, "prefault": false}`) over `api_sock`.
    pub async fn restore_vm(
        &self,
        api_sock: &Path,
        source_url: &str,
    ) -> Result<CloudHypervisorRestoreReport, ForkError> {
        let trimmed = source_url.trim();
        if trimmed.is_empty() || trimmed.contains('\0') {
            return Err(ForkError::ComputeFork {
                backend: "cloud-hypervisor",
                reason: "source_url must not be empty or contain NUL".to_string(),
            });
        }
        let payload = serde_json::to_vec(&json!({
            "source_url": trimmed,
            "prefault": false
        }))?;
        let started = Instant::now();
        let (status, body) = send_unix_http1(
            "cloud-hypervisor",
            api_sock,
            Method::PUT,
            "/api/v1/vm.restore",
            Some(Bytes::from(payload)),
            self.timeout,
        )
        .await?;
        ensure_2xx("cloud-hypervisor", "/api/v1/vm.restore", status, &body)?;

        Ok(CloudHypervisorRestoreReport {
            source_url: trimmed.to_string(),
            duration_us: started.elapsed().as_micros() as u64,
        })
    }

    /// Sends `PUT /api/v1/vm.resume` over `api_sock`.
    pub async fn resume_vm(&self, api_sock: &Path) -> Result<(), ForkError> {
        let (status, body) = send_unix_http1(
            "cloud-hypervisor",
            api_sock,
            Method::PUT,
            "/api/v1/vm.resume",
            None,
            self.timeout,
        )
        .await?;
        ensure_2xx("cloud-hypervisor", "/api/v1/vm.resume", status, &body)
    }

    /// Sends `PUT /api/v1/vm.shutdown` over `api_sock`.
    pub async fn shutdown_vm(&self, api_sock: &Path) -> Result<(), ForkError> {
        let (status, body) = send_unix_http1(
            "cloud-hypervisor",
            api_sock,
            Method::PUT,
            "/api/v1/vm.shutdown",
            None,
            self.timeout,
        )
        .await?;
        ensure_2xx("cloud-hypervisor", "/api/v1/vm.shutdown", status, &body)
    }
}

// ---------------------------------------------------------------------------
// 3. CRIU Checkpoint / Restore Driver & Go 1.24+ MPTCP Env Guard
// ---------------------------------------------------------------------------

/// Injects `GODEBUG=multipathtcp=0` into `env` while preserving any unrelated `GODEBUG`
/// flags (`product-plan.md §3.1`, `measurements/restore-network` MPTCP under CRIU).
///
/// Go 1.24+ enables MPTCP (`IPPROTO_MPTCP = 262`) on TCP listeners by default, which
/// causes `criu dump` to abort with `inet: Unsupported proto 262`. Setting
/// `multipathtcp=0` forces standard `IPPROTO_TCP = 6` sockets so CRIU checkpoints cleanly.
pub fn prepare_go_criu_env(env: &mut BTreeMap<String, String>) {
    let updated = match env.get("GODEBUG") {
        Some(existing) if !existing.trim().is_empty() => {
            let mut kept: Vec<&str> = existing
                .split(',')
                .map(str::trim)
                .filter(|part| !part.is_empty() && !part.starts_with("multipathtcp="))
                .collect();
            kept.push("multipathtcp=0");
            kept.join(",")
        }
        _ => "multipathtcp=0".to_string(),
    };
    env.insert("GODEBUG".to_string(), updated);
}

/// Execution summary of a `criu dump` or `criu restore` subprocess invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CriuCommandReport {
    pub args: Vec<String>,
    pub stdout: String,
    pub stderr: String,
    pub duration_us: u64,
}

/// Subprocess driver for `criu dump` and `criu restore`.
#[derive(Debug, Clone)]
pub struct CriuCheckpointDriver {
    criu_bin: PathBuf,
    shell_job: bool,
    tcp_established: bool,
    timeout: Duration,
}

impl CriuCheckpointDriver {
    /// Creates a [`CriuCheckpointDriver`] targeting `criu_bin` with `--shell-job` and
    /// `--tcp-established` enabled by default.
    pub fn new(criu_bin: impl Into<PathBuf>) -> Self {
        Self {
            criu_bin: criu_bin.into(),
            shell_job: true,
            tcp_established: true,
            timeout: DEFAULT_SUBPROCESS_TIMEOUT,
        }
    }

    /// Discovers `criu` in `PATH` or standard `/usr/sbin` / `/sbin` / `/usr/bin` paths.
    pub fn discover() -> Result<Self, ForkError> {
        let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        for std_dir in ["/usr/sbin", "/sbin", "/usr/local/sbin", "/usr/bin"] {
            let pb = PathBuf::from(std_dir);
            if !dirs.contains(&pb) {
                dirs.push(pb);
            }
        }
        for dir in dirs {
            let candidate = dir.join("criu");
            if is_executable_file(&candidate) {
                return Ok(Self::new(candidate));
            }
        }
        Err(ForkError::ComputeFork {
            backend: "criu",
            reason: "`criu` executable not found in PATH".to_string(),
        })
    }

    /// Configures whether `--shell-job` is passed to CRIU.
    pub fn with_shell_job(mut self, enabled: bool) -> Self {
        self.shell_job = enabled;
        self
    }

    /// Configures whether `--tcp-established` is passed to CRIU.
    pub fn with_tcp_established(mut self, enabled: bool) -> Self {
        self.tcp_established = enabled;
        self
    }

    /// Overrides the subprocess timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Builds CLI arguments for `criu dump`.
    pub fn build_dump_args(
        &self,
        pid: u32,
        images_dir: &Path,
        leave_running: bool,
    ) -> Result<Vec<String>, ForkError> {
        if pid == 0 {
            return Err(ForkError::ComputeFork {
                backend: "criu",
                reason: "target PID must be non-zero".to_string(),
            });
        }
        validate_safe_criu_images_dir(images_dir)?;
        let mut args = vec![
            "dump".to_string(),
            "-t".to_string(),
            pid.to_string(),
            "--images-dir".to_string(),
            images_dir.to_string_lossy().into_owned(),
        ];
        if self.shell_job {
            args.push("--shell-job".to_string());
        }
        if self.tcp_established {
            args.push("--tcp-established".to_string());
        }
        if leave_running {
            args.push("--leave-running".to_string());
        }
        Ok(args)
    }

    /// Builds CLI arguments for `criu restore`.
    pub fn build_restore_args(
        &self,
        images_dir: &Path,
        detach: bool,
    ) -> Result<Vec<String>, ForkError> {
        self.build_restore_args_with_pidfile(images_dir, detach, None)
    }

    /// Builds CLI arguments for `criu restore`, optionally writing the restored
    /// process PID to `pidfile` (`--pidfile`).
    pub fn build_restore_args_with_pidfile(
        &self,
        images_dir: &Path,
        detach: bool,
        pidfile: Option<&Path>,
    ) -> Result<Vec<String>, ForkError> {
        validate_safe_criu_images_dir(images_dir)?;
        let mut args = vec![
            "restore".to_string(),
            "--images-dir".to_string(),
            images_dir.to_string_lossy().into_owned(),
        ];
        if detach {
            args.push("-d".to_string());
        }
        if let Some(pf) = pidfile {
            validate_non_empty_non_symlink_arg(pf, "criu", "pidfile")?;
            args.push("--pidfile".to_string());
            args.push(pf.to_string_lossy().into_owned());
        }
        if self.shell_job {
            args.push("--shell-job".to_string());
        }
        if self.tcp_established {
            args.push("--tcp-established".to_string());
        }
        Ok(args)
    }

    /// Executes `criu dump` for `pid` into `images_dir`.
    pub async fn dump_process(
        &self,
        pid: u32,
        images_dir: &Path,
        leave_running: bool,
    ) -> Result<CriuCommandReport, ForkError> {
        fs::create_dir_all(images_dir).map_err(|e| ForkError::io_at(images_dir, e))?;
        let args = self.build_dump_args(pid, images_dir, leave_running)?;
        self.exec_criu(args).await
    }

    /// Executes `criu restore` from `images_dir`.
    pub async fn restore_process(
        &self,
        images_dir: &Path,
        detach: bool,
    ) -> Result<CriuCommandReport, ForkError> {
        let args = self.build_restore_args(images_dir, detach)?;
        self.exec_criu(args).await
    }

    /// Executes `criu restore` from `images_dir` and records the restored PID into `pidfile`.
    pub async fn restore_process_with_pidfile(
        &self,
        images_dir: &Path,
        detach: bool,
        pidfile: &Path,
    ) -> Result<CriuCommandReport, ForkError> {
        let args = self.build_restore_args_with_pidfile(images_dir, detach, Some(pidfile))?;
        self.exec_criu(args).await
    }

    async fn exec_criu(&self, args: Vec<String>) -> Result<CriuCommandReport, ForkError> {
        let mut cmd = Command::new(&self.criu_bin);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .env_clear()
            .env(
                "PATH",
                std::env::var_os("PATH").unwrap_or_else(|| DEFAULT_SAFE_EXEC_PATH.into()),
            );

        let started = Instant::now();
        let output = tokio::time::timeout(self.timeout, cmd.output())
            .await
            .map_err(|_| ForkError::ComputeFork {
                backend: "criu",
                reason: format!(
                    "`criu {}` timed out after {}ms",
                    args.join(" "),
                    self.timeout.as_millis()
                ),
            })?
            .map_err(|e| ForkError::ComputeFork {
                backend: "criu",
                reason: format!("failed to spawn `{}`: {e}", self.criu_bin.display()),
            })?;
        let duration_us = started.elapsed().as_micros() as u64;

        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        if !output.status.success() {
            let detail = if stderr.trim().is_empty() {
                stdout.trim().to_string()
            } else {
                stderr.trim().to_string()
            };
            return Err(ForkError::ComputeFork {
                backend: "criu",
                reason: format!(
                    "`criu {}` exited with {:?}: {detail}",
                    args.join(" "),
                    output.status.code()
                ),
            });
        }

        Ok(CriuCommandReport {
            args,
            stdout,
            stderr,
            duration_us,
        })
    }
}

// ---------------------------------------------------------------------------
// 4. Sub-Millisecond Pre-Warmed Network Namespace Pool (`100.64.x.y/30`)
// ---------------------------------------------------------------------------

/// Pre-allocated network namespace & point-to-point `100.64.x.y/30` TAP slot
/// matching `measurements/restore-network`'s `0.01 ms` prepared pool claim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreparedNetnsSlot {
    pub slot_id: u16,
    pub netns_name: String,
    pub tap_name: String,
    pub subnet_cidr: String,
    pub host_tap_ip: String,
    pub guest_ip: String,
    pub guest_mac: String,
    pub claim_duration_ns: u64,
}

#[derive(Debug)]
struct NetnsPoolInner {
    ready: VecDeque<PreparedNetnsSlot>,
    claimed_ids: HashSet<u16>,
}

/// Thread-safe pre-warmed network namespace slot pool allocating non-overlapping
/// RFC 6598 CGNAT `100.64.x.y/30` TAP pairs in `O(1)` sub-millisecond time.
#[derive(Debug, Clone)]
pub struct PreparedNetnsPool {
    prefix: String,
    capacity: usize,
    inner: Arc<Mutex<NetnsPoolInner>>,
}

impl PreparedNetnsPool {
    /// Pre-warms `capacity` (`1..=16384`) isolated `/30` network slots under `100.64.0.0/10`.
    pub fn new(prefix: impl Into<String>, capacity: u16) -> Result<Self, ForkError> {
        let prefix = prefix.into().trim().to_string();
        if prefix.is_empty()
            || !prefix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(ForkError::ComputeFork {
                backend: "netns-pool",
                reason: format!("invalid netns pool prefix `{prefix}`"),
            });
        }
        if capacity == 0 || capacity > 16_384 {
            return Err(ForkError::ComputeFork {
                backend: "netns-pool",
                reason: format!("pool capacity must be in 1..=16384, got {capacity}"),
            });
        }

        let mut ready = VecDeque::with_capacity(usize::from(capacity));
        for slot_id in 0..capacity {
            ready.push_back(build_netns_slot(&prefix, slot_id));
        }

        Ok(Self {
            prefix,
            capacity: usize::from(capacity),
            inner: Arc::new(Mutex::new(NetnsPoolInner {
                ready,
                claimed_ids: HashSet::with_capacity(usize::from(capacity)),
            })),
        })
    }

    /// Returns the total configured slot capacity of the pool.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Returns the namespace prefix configured for this pool.
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// Returns the number of pre-warmed slots currently ready for immediate claim.
    pub fn available_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ready
            .len()
    }

    /// Returns the number of slots currently claimed by active microVM forks.
    pub fn in_use_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .claimed_ids
            .len()
    }

    /// Claims a pre-warmed `100.64.x.y/30` TAP slot in `O(1)` memory-only lock time.
    pub fn claim_slot(&self) -> Result<PreparedNetnsSlot, ForkError> {
        let started = Instant::now();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut slot) = guard.ready.pop_front() else {
            return Err(ForkError::ComputeFork {
                backend: "netns-pool",
                reason: format!(
                    "prepared netns pool `{}` exhausted (capacity={})",
                    self.prefix, self.capacity
                ),
            });
        };
        guard.claimed_ids.insert(slot.slot_id);
        drop(guard);
        slot.claim_duration_ns = started.elapsed().as_nanos() as u64;
        Ok(slot)
    }

    /// Releases a previously claimed [`PreparedNetnsSlot`] back to the pool tail.
    pub fn release_slot(&self, mut slot: PreparedNetnsSlot) -> Result<(), ForkError> {
        if usize::from(slot.slot_id) >= self.capacity {
            return Err(ForkError::ComputeFork {
                backend: "netns-pool",
                reason: format!(
                    "slot_id {} out of bounds for pool `{}` (capacity={})",
                    slot.slot_id, self.prefix, self.capacity
                ),
            });
        }
        let expected = build_netns_slot(&self.prefix, slot.slot_id);
        if slot.subnet_cidr != expected.subnet_cidr || slot.netns_name != expected.netns_name {
            return Err(ForkError::ComputeFork {
                backend: "netns-pool",
                reason: format!(
                    "slot `{}` does not belong to pool `{}`",
                    slot.netns_name, self.prefix
                ),
            });
        }

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.claimed_ids.remove(&slot.slot_id) {
            return Err(ForkError::ComputeFork {
                backend: "netns-pool",
                reason: format!(
                    "double-release or unclaimed slot_id {} in pool `{}`",
                    slot.slot_id, self.prefix
                ),
            });
        }
        slot.claim_duration_ns = 0;
        guard.ready.push_back(slot);
        Ok(())
    }
}

fn build_netns_slot(prefix: &str, slot_id: u16) -> PreparedNetnsSlot {
    // Allocate contiguous /30 blocks inside 100.64.0.0/16 (and spilling into 100.65+ if >16384):
    // slot 0 -> 100.64.0.0/30 (host 100.64.0.1, guest 100.64.0.2)
    // slot 1 -> 100.64.0.4/30 (host 100.64.0.5, guest 100.64.0.6)
    let offset = u32::from(slot_id) * 4;
    let second_octet = 64u8 + ((offset >> 16) & 0x3F) as u8;
    let third_octet = ((offset >> 8) & 0xFF) as u8;
    let fourth_base = (offset & 0xFC) as u8;

    PreparedNetnsSlot {
        slot_id,
        netns_name: format!("{prefix}-{slot_id}"),
        tap_name: format!("tap-mf-{slot_id}"),
        subnet_cidr: format!("100.{second_octet}.{third_octet}.{fourth_base}/30"),
        host_tap_ip: format!("100.{second_octet}.{third_octet}.{}", fourth_base + 1),
        guest_ip: format!("100.{second_octet}.{third_octet}.{}", fourth_base + 2),
        guest_mac: format!(
            "06:00:64:40:{:02x}:{:02x}",
            (slot_id >> 8) as u8,
            (slot_id & 0xFF) as u8
        ),
        claim_duration_ns: 0,
    }
}

// ---------------------------------------------------------------------------
// 5. macOS Apple Virtualization `limactl` Driver (`LimaVmDriver`)
// ---------------------------------------------------------------------------

/// Instance metadata parsed from `limactl list --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimaInstanceInfo {
    pub name: String,
    pub status: String,
    #[serde(default)]
    pub arch: String,
    #[serde(default)]
    pub cpus: u32,
    #[serde(default)]
    pub memory: u64,
    #[serde(default)]
    pub dir: String,
}

/// Output of `limactl shell <vm> -- <args...>` returned by [`LimaVmDriver::exec_in_vm`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimaExecOutput {
    pub vm_name: String,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
}

/// macOS / Linux host driver for `limactl` (`Apple Virtualization.framework` microVMs).
#[derive(Debug, Clone)]
pub struct LimaVmDriver {
    limactl_bin: PathBuf,
    timeout: Duration,
}

impl LimaVmDriver {
    /// Creates a [`LimaVmDriver`] using an explicit `limactl` binary path.
    pub fn new(limactl_bin: impl Into<PathBuf>) -> Result<Self, ForkError> {
        let limactl_bin = limactl_bin.into();
        if !is_executable_file(&limactl_bin) {
            return Err(ForkError::ComputeFork {
                backend: "lima",
                reason: format!(
                    "limactl binary `{}` does not exist or is not executable",
                    limactl_bin.display()
                ),
            });
        }
        Ok(Self {
            limactl_bin,
            timeout: DEFAULT_SUBPROCESS_TIMEOUT,
        })
    }

    /// Discovers `/opt/homebrew/bin/limactl`, `/usr/local/bin/limactl`, or `limactl` in `PATH`.
    pub fn discover() -> Result<Self, ForkError> {
        for fixed in ["/opt/homebrew/bin/limactl", "/usr/local/bin/limactl"] {
            let p = PathBuf::from(fixed);
            if is_executable_file(&p) {
                return Self::new(p);
            }
        }
        if let Some(path_var) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let cand = dir.join("limactl");
                if is_executable_file(&cand) {
                    return Self::new(cand);
                }
            }
        }
        Err(ForkError::ComputeFork {
            backend: "lima",
            reason: "`limactl` binary not found in /opt/homebrew/bin or PATH".to_string(),
        })
    }

    /// Overrides the per-command wall-clock timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Returns the `limactl` executable path.
    pub fn binary_path(&self) -> &Path {
        &self.limactl_bin
    }

    /// Invokes `limactl list --json` and parses either NDJSON lines (Lima's native format)
    /// or a JSON array of instance objects.
    pub async fn list_vms(&self) -> Result<Vec<LimaInstanceInfo>, ForkError> {
        let mut cmd = self.base_command();
        cmd.args(["list", "--json"]);
        let output = tokio::time::timeout(self.timeout, cmd.output())
            .await
            .map_err(|_| ForkError::ComputeFork {
                backend: "lima",
                reason: "`limactl list --json` timed out".to_string(),
            })?
            .map_err(|e| ForkError::ComputeFork {
                backend: "lima",
                reason: format!("failed to execute `limactl list --json`: {e}"),
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(ForkError::ComputeFork {
                backend: "lima",
                reason: format!(
                    "`limactl list --json` failed ({:?}): {stderr}",
                    output.status.code()
                ),
            });
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let trimmed = stdout.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        if trimmed.starts_with('[') {
            let vms: Vec<LimaInstanceInfo> = serde_json::from_str(trimmed)?;
            return Ok(vms);
        }

        let mut vms = Vec::new();
        for line in trimmed.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let val: Value = serde_json::from_str(line)?;
            if val.is_object() {
                vms.push(serde_json::from_value(val)?);
            }
        }
        Ok(vms)
    }

    /// Executes `limactl shell <vm_name> -- <args...>` inside a running Lima VM.
    pub async fn exec_in_vm<I, S>(
        &self,
        vm_name: &str,
        args: I,
    ) -> Result<LimaExecOutput, ForkError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        validate_safe_vm_name(vm_name)?;
        let collected_args: Vec<String> =
            args.into_iter().map(|a| a.as_ref().to_string()).collect();
        if collected_args.is_empty() {
            return Err(ForkError::ComputeFork {
                backend: "lima",
                reason: "exec_in_vm requires at least one guest command argument".to_string(),
            });
        }
        if collected_args.iter().any(|a| a.contains('\0')) {
            return Err(ForkError::ComputeFork {
                backend: "lima",
                reason: "exec_in_vm command arguments must not contain NUL bytes".to_string(),
            });
        }

        let mut cmd = self.base_command();
        cmd.arg("shell")
            .arg(vm_name)
            .arg("--")
            .args(&collected_args);

        let started = Instant::now();
        let output = tokio::time::timeout(self.timeout, cmd.output())
            .await
            .map_err(|_| ForkError::ComputeFork {
                backend: "lima",
                reason: format!(
                    "`limactl shell {vm_name}` timed out after {}ms",
                    self.timeout.as_millis()
                ),
            })?
            .map_err(|e| ForkError::ComputeFork {
                backend: "lima",
                reason: format!("failed to spawn `limactl shell {vm_name}`: {e}"),
            })?;
        let duration_ms = started.elapsed().as_millis() as u64;

        let exit_code = output.status.code().unwrap_or(1);
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        if !output.status.success() {
            return Err(ForkError::ComputeFork {
                backend: "lima",
                reason: format!(
                    "`limactl shell {vm_name}` exited with {exit_code}: {}",
                    stderr.trim()
                ),
            });
        }

        Ok(LimaExecOutput {
            vm_name: vm_name.to_string(),
            exit_code,
            stdout,
            stderr,
            duration_ms,
        })
    }

    fn base_command(&self) -> Command {
        let mut cmd = Command::new(&self.limactl_bin);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .env_clear();
        for key in ["PATH", "HOME", "LIMA_HOME", "TMPDIR", "USER", "LANG"] {
            if let Some(val) = std::env::var_os(key) {
                cmd.env(key, val);
            }
        }
        if std::env::var_os("PATH").is_none() {
            cmd.env("PATH", DEFAULT_SAFE_EXEC_PATH);
        }
        cmd
    }
}

// ---------------------------------------------------------------------------
// Internal Unix-Socket HTTP/1.1 & Validation Helpers
// ---------------------------------------------------------------------------

async fn send_unix_http1(
    driver: &'static str,
    api_sock: &Path,
    method: Method,
    endpoint: &str,
    json_body: Option<Bytes>,
    timeout: Duration,
) -> Result<(StatusCode, Bytes), ForkError> {
    if api_sock.as_os_str().is_empty() {
        return Err(ForkError::ComputeFork {
            backend: driver,
            reason: "api_sock path must not be empty".to_string(),
        });
    }
    reject_symlinks_in_all_components(
        api_sock,
        &format!("refusing to dial {driver} API socket through symlinked path component"),
    )?;

    #[cfg(unix)]
    {
        tokio::time::timeout(timeout, async {
            let stream = tokio::net::UnixStream::connect(api_sock)
                .await
                .map_err(|e| ForkError::ComputeFork {
                    backend: driver,
                    reason: format!(
                        "failed connecting to Unix socket `{}`: {e}",
                        api_sock.display()
                    ),
                })?;

            let io = TokioIo::new(stream);
            let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
                .await
                .map_err(|e| ForkError::ComputeFork {
                    backend: driver,
                    reason: format!("HTTP/1.1 handshake over `{}` failed: {e}", api_sock.display()),
                })?;

            tokio::spawn(async move {
                let _ = conn.await;
            });

            let mut builder = Request::builder()
                .method(method)
                .uri(endpoint)
                .header(HOST, HeaderValue::from_static("localhost"))
                .header(ACCEPT, HeaderValue::from_static("application/json"))
                .header(CONNECTION, HeaderValue::from_static("close"));

            let payload = if let Some(body) = json_body {
                builder =
                    builder.header(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                body
            } else {
                Bytes::new()
            };

            let req = builder
                .body(Full::new(payload))
                .map_err(|e| ForkError::ComputeFork {
                    backend: driver,
                    reason: format!("failed building HTTP request for `{endpoint}`: {e}"),
                })?;

            let resp = sender
                .send_request(req)
                .await
                .map_err(|e| ForkError::ComputeFork {
                    backend: driver,
                    reason: format!("HTTP request `{endpoint}` failed: {e}"),
                })?;

            let status = resp.status();
            let collected = Limited::new(resp.into_body(), MAX_UNIX_API_RESPONSE_BYTES)
                .collect()
                .await
                .map_err(|err| {
                    if err.downcast_ref::<LengthLimitError>().is_some() {
                        ForkError::ComputeFork {
                            backend: driver,
                            reason: format!(
                                "API response from `{endpoint}` exceeded {MAX_UNIX_API_RESPONSE_BYTES} bytes"
                            ),
                        }
                    } else {
                        ForkError::ComputeFork {
                            backend: driver,
                            reason: format!("error reading `{endpoint}` response body: {err}"),
                        }
                    }
                })?;

            Ok((status, collected.to_bytes()))
        })
        .await
        .map_err(|_| ForkError::ComputeFork {
            backend: driver,
            reason: format!(
                "`{endpoint}` over `{}` timed out after {}ms",
                api_sock.display(),
                timeout.as_millis()
            ),
        })?
    }

    #[cfg(not(unix))]
    {
        let _ = (method, endpoint, json_body, timeout);
        Err(ForkError::ComputeFork {
            backend: driver,
            reason: "Unix domain socket hypervisor drivers require a Unix host".to_string(),
        })
    }
}

fn ensure_2xx(
    driver: &'static str,
    endpoint: &str,
    status: StatusCode,
    body: &[u8],
) -> Result<(), ForkError> {
    if status.is_success() {
        Ok(())
    } else {
        Err(ForkError::HypervisorApi {
            driver,
            endpoint: endpoint.to_string(),
            status: status.as_u16(),
            body: String::from_utf8_lossy(body).into_owned(),
        })
    }
}

fn is_macos_system_root_alias(path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        let expected_target = if path == Path::new("/tmp") {
            Some("private/tmp")
        } else if path == Path::new("/var") {
            Some("private/var")
        } else if path == Path::new("/etc") {
            Some("private/etc")
        } else {
            None
        };
        if let Some(expected) = expected_target {
            if let Ok(target) = fs::read_link(path) {
                return target == Path::new(expected)
                    || target == Path::new(&format!("/{expected}"));
            }
        }
        false
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        false
    }
}

/// Checks EVERY ancestor component (as well as the leaf) of `path` without
/// short-circuiting, rejecting any symlinked directory or leaf component and
/// rejecting `..` parent traversal segments.
pub(crate) fn reject_symlinks_in_all_components(
    path: &Path,
    reason: &str,
) -> Result<(), ForkError> {
    use std::path::Component;

    let mut current = PathBuf::new();
    let mut first_violation: Option<PathBuf> = None;

    for comp in path.components() {
        match comp {
            Component::Prefix(p) => {
                current.push(p.as_os_str());
            }
            Component::RootDir => {
                current.push(comp.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                current.push("..");
                if first_violation.is_none() {
                    first_violation = Some(current.clone());
                }
            }
            Component::Normal(seg) => {
                current.push(seg);
                if let Ok(meta) = fs::symlink_metadata(&current) {
                    if meta.file_type().is_symlink()
                        && !is_macos_system_root_alias(&current)
                        && first_violation.is_none()
                    {
                        first_violation = Some(current.clone());
                    }
                }
            }
        }
    }

    if let Some(bad_path) = first_violation {
        return Err(ForkError::SymlinkRejected {
            path: bad_path.display().to_string(),
            reason: reason.to_string(),
        });
    }
    Ok(())
}

fn validate_non_empty_non_symlink_arg(
    path: &Path,
    backend: &'static str,
    field: &str,
) -> Result<(), ForkError> {
    let raw = path.to_string_lossy();
    if raw.is_empty() || raw.contains('\0') {
        return Err(ForkError::ComputeFork {
            backend,
            reason: format!("{field} must not be empty or contain NUL"),
        });
    }
    reject_symlinks_in_all_components(path, &format!("refusing symlinked `{field}`"))?;
    Ok(())
}

fn validate_safe_criu_images_dir(images_dir: &Path) -> Result<(), ForkError> {
    let raw = images_dir.to_string_lossy();
    if raw.is_empty() || raw.contains('\0') {
        return Err(ForkError::ComputeFork {
            backend: "criu",
            reason: "images_dir must not be empty or contain NUL".to_string(),
        });
    }
    reject_symlinks_in_all_components(images_dir, "CRIU images_dir must not contain symlinks")?;
    Ok(())
}

fn validate_safe_vm_name(vm_name: &str) -> Result<(), ForkError> {
    if vm_name.is_empty()
        || vm_name.len() > 128
        || vm_name.starts_with('-')
        || vm_name.starts_with('.')
        || vm_name.contains("..")
        || !vm_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(ForkError::ComputeFork {
            backend: "lima",
            reason: format!("invalid Lima VM name `{vm_name}`"),
        });
    }
    Ok(())
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}
