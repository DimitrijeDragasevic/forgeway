//! Kernel-enforced network isolation for forks:
//! - Linux: dedicated network namespace (`ip netns`) with a bit-bucket `dummy0` default
//!   route and `nftables` `policy drop` + `out_dropped` counter (modeled on
//!   `measurements/real-app/guest/netns-b.sh`).
//! - macOS: Seatbelt (`sandbox-exec`) profile denying all non-loopback `network-outbound`.
//!
//! Fail-closed: `SealedNetworkHandle::verified` is `true` ONLY after live kernel rules
//! have been loaded and verified.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use fw_protocol::{ForkRuntimeStatus, IsolationProbeReport};
use sha2::{Digest, Sha256};

use crate::ForkError;

/// Options controlling kernel-enforced fork network and filesystem isolation.
#[derive(Debug, Clone, Default)]
pub struct SealedNetworkOptions {
    /// Host-owned state directory (outside writable `fork_dir`) for storing
    /// `seatbelt.sb` and the per-fork private tmpdir on macOS.
    pub state_dir: Option<PathBuf>,
    /// Explicit loopback ports allowed inside the macOS Seatbelt sandbox.
    /// Wildcard `localhost:*` is never permitted.
    pub allowed_loopback_ports: Vec<u16>,
    /// Optional additional read-only directories (such as the application repository
    /// root) that the sandboxed service may read without write permission.
    pub extra_read_dirs: Vec<PathBuf>,
}

/// Proof handle returned once a fork's network boundary is created and verified.
#[derive(Debug, Clone)]
pub struct SealedNetworkHandle {
    pub isolation_kind: String,
    pub netns_name: Option<String>,
    pub nft_table: Option<String>,
    pub seatbelt_profile: Option<PathBuf>,
    pub private_tmp_dir: Option<PathBuf>,
    pub verified: bool,
}

/// Deterministic short identifier safe for Linux `ip netns` and `nftables` table names.
pub fn derive_isolation_names(fork_id: &str) -> (String, String) {
    let mut hasher = Sha256::new();
    hasher.update(fork_id.as_bytes());
    let digest = hex::encode(hasher.finalize());
    let short_hash = &digest[..8];
    let safe_prefix: String = fork_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(16)
        .collect();
    let netns = format!("fw-fork-{safe_prefix}-{short_hash}");
    let nft_table = format!("fwguard_{short_hash}");
    (netns, nft_table)
}

/// Creates and verifies a network-sealed boundary for `fork_id`.
/// Fails closed if the host lacks required kernel isolation primitives.
pub fn create_and_verify_sealed_network(
    fork_id: &str,
    fork_dir: &Path,
) -> Result<SealedNetworkHandle, ForkError> {
    create_and_verify_sealed_network_with_options(
        fork_id,
        fork_dir,
        &SealedNetworkOptions::default(),
    )
}

/// Creates and verifies a network-sealed boundary for `fork_id` with explicit
/// host state directory and allowed loopback ports.
pub fn create_and_verify_sealed_network_with_options(
    fork_id: &str,
    #[cfg_attr(target_os = "linux", allow(unused_variables))] fork_dir: &Path,
    #[cfg_attr(target_os = "linux", allow(unused_variables))] options: &SealedNetworkOptions,
) -> Result<SealedNetworkHandle, ForkError> {
    #[cfg(target_os = "linux")]
    {
        seal_linux_netns(fork_id)
    }
    #[cfg(target_os = "macos")]
    {
        seal_macos_seatbelt(fork_id, fork_dir, options)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (fork_id, fork_dir, options);
        Err(ForkError::IsolationFailed {
            reason: "kernel network sealing is only implemented on Linux (netns+nftables) and macOS (Seatbelt)".to_string(),
        })
    }
}

/// Tears down a previously created network boundary (best-effort idempotent cleanup).
pub fn teardown_sealed_network(netns_name: Option<&str>, seatbelt_profile: Option<&Path>) {
    #[cfg(target_os = "linux")]
    if let Some(ns) = netns_name {
        if let Ok(pids_out) = run_privileged("ip", &["netns", "pids", ns]) {
            let pids: Vec<u32> = String::from_utf8_lossy(&pids_out)
                .split_whitespace()
                .filter_map(|tok| tok.parse::<u32>().ok())
                .filter(|&p| p > 1)
                .collect();
            for &pid in &pids {
                crate::compute::stop_pid_gracefully(pid);
            }
        }
        let _ = run_privileged("ip", &["netns", "del", ns]);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = netns_name;

    if let Some(sb) = seatbelt_profile {
        let _ = fs::remove_file(sb);
        if let (Some(parent), Some(stem)) = (sb.parent(), sb.file_stem().and_then(|s| s.to_str())) {
            let tmp_dir = parent.join(format!("tmp-{stem}"));
            if tmp_dir.is_dir() {
                let _ = fs::remove_dir_all(&tmp_dir);
            }
        }
    }
}

/// Renders a deny-default macOS Seatbelt (SBPL) policy for a fork.
///
/// - Starts from `(deny default)` with explicit minimal process/sysctl/metadata allowlist.
/// - Permits reads ONLY on standard OS runtime paths plus canonical `fork_dir` and
///   per-fork private tmpdir (explicitly denying `$HOME/.ssh`, `$HOME/.aws`, and
///   `.forgeway/signing.seed`).
/// - Permits writes ONLY inside canonical `fork_dir`, canonical per-fork private tmpdir,
///   and `/dev/null`.
/// - Restricts loopback networking strictly to `allowed_loopback_ports` (never wildcard
///   `localhost:*` and never unrestricted `unix-socket`).
pub fn render_macos_seatbelt_profile(
    canonical_fork_dir: &Path,
    canonical_tmp_dir: &Path,
    allowed_loopback_ports: &[u16],
) -> Result<String, ForkError> {
    render_macos_seatbelt_profile_with_reads(
        canonical_fork_dir,
        canonical_tmp_dir,
        &[],
        allowed_loopback_ports,
    )
}

/// Renders a deny-default macOS Seatbelt (SBPL) policy for a fork with optional
/// additional read-only directories (e.g., application source repo root).
pub fn render_macos_seatbelt_profile_with_reads(
    canonical_fork_dir: &Path,
    canonical_tmp_dir: &Path,
    extra_read_dirs: &[PathBuf],
    allowed_loopback_ports: &[u16],
) -> Result<String, ForkError> {
    let fork_str = validate_sbpl_path(canonical_fork_dir, "fork_dir")?;
    let tmp_str = validate_sbpl_path(canonical_tmp_dir, "private_tmp_dir")?;

    let mut profile = String::from(
        "(version 1)\n\
(deny default)\n\
(allow process-exec process-fork signal sysctl-read file-read-metadata file-map-executable process-info-pidinfo)\n\
(allow mach-lookup (global-name \"com.apple.system.logger\") (global-name \"com.apple.SystemConfiguration.configd\"))\n\
(allow file-read*\n\
    (literal \"/\")\n\
    (subpath \"/usr\")\n\
    (subpath \"/bin\")\n\
    (subpath \"/sbin\")\n\
    (subpath \"/Library\")\n\
    (subpath \"/System\")\n\
    (subpath \"/opt/homebrew\")\n\
    (subpath \"/private/var/db\")\n\
    (subpath \"/dev\")\n",
    );
    profile.push_str(&format!("    (subpath \"{fork_str}\")\n"));
    profile.push_str(&format!("    (subpath \"{tmp_str}\")\n"));
    for dir in extra_read_dirs {
        let canonical = fs::canonicalize(dir).unwrap_or_else(|_| dir.clone());
        let dir_str = validate_sbpl_path(&canonical, "extra_read_dir")?;
        profile.push_str(&format!("    (subpath \"{dir_str}\")\n"));
    }
    profile.push_str(")\n");

    profile.push_str("(allow file-write*\n");
    profile.push_str(&format!("    (subpath \"{fork_str}\")\n"));
    profile.push_str(&format!("    (subpath \"{tmp_str}\")\n"));
    profile.push_str("    (literal \"/dev/null\")\n");
    profile.push_str(")\n");

    // Explicit defense-in-depth denies for sensitive credentials and signing material.
    profile.push_str("(deny file-read* (regex #\"/\\.forgeway/signing\\.seed$\"))\n");
    profile.push_str("(deny file-write* (regex #\"/\\.forgeway/signing\\.seed$\"))\n");
    for pat in [
        "/\\.ssh(/|$)",
        "/\\.aws(/|$)",
        "/\\.kube(/|$)",
        "/\\.gnupg(/|$)",
        "/\\.docker(/|$)",
        "/\\.netrc$",
        "/\\.gitconfig$",
        "/\\.cargo/credentials(\\.toml)?$",
        "/Library/Keychains(/|$)",
    ] {
        profile.push_str(&format!("(deny file-read* (regex #\"{pat}\"))\n"));
        profile.push_str(&format!("(deny file-write* (regex #\"{pat}\"))\n"));
    }

    let mut ports: Vec<u16> = allowed_loopback_ports
        .iter()
        .copied()
        .filter(|&p| p != 0)
        .collect();
    ports.sort_unstable();
    ports.dedup();
    for port in ports {
        profile.push_str(&format!(
            "(allow network-outbound (remote ip \"localhost:{port}\"))\n\
             (allow network-bind (local ip \"localhost:{port}\"))\n\
             (allow network-inbound (local ip \"localhost:{port}\"))\n"
        ));
    }

    Ok(profile)
}

/// Updates an existing host-owned macOS Seatbelt profile with exact allocated
/// loopback ports and read-only source directories before launching the fork service.
pub fn update_macos_seatbelt_profile(
    profile_path: &Path,
    fork_dir: &Path,
    extra_read_dirs: &[PathBuf],
    allowed_loopback_ports: &[u16],
) -> Result<(), ForkError> {
    let canonical_fork_dir =
        fs::canonicalize(fork_dir).map_err(|e| ForkError::io_at(fork_dir, e))?;
    let private_tmp_dir = profile_path
        .parent()
        .and_then(|parent| {
            profile_path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(|stem| parent.join(format!("tmp-{stem}")))
        })
        .ok_or_else(|| ForkError::IsolationFailed {
            reason: format!("invalid seatbelt profile path `{}`", profile_path.display()),
        })?;
    let canonical_tmp_dir =
        fs::canonicalize(&private_tmp_dir).map_err(|e| ForkError::io_at(&private_tmp_dir, e))?;
    let profile = render_macos_seatbelt_profile_with_reads(
        &canonical_fork_dir,
        &canonical_tmp_dir,
        extra_read_dirs,
        allowed_loopback_ports,
    )?;
    crate::storage::write_host_private_file(profile_path, profile.as_bytes())?;
    Ok(())
}

fn validate_sbpl_path(path: &Path, label: &str) -> Result<String, ForkError> {
    let s = path.to_string_lossy();
    if s.is_empty()
        || !path.is_absolute()
        || s.contains('"')
        || s.contains('\\')
        || s.contains('\n')
        || s.contains('\r')
        || s.contains('\0')
    {
        return Err(ForkError::IsolationFailed {
            reason: format!(
                "invalid {label} path `{}` for macOS Seatbelt profile",
                path.display()
            ),
        });
    }
    Ok(s.into_owned())
}

/// Runs active raw TCP, UDP, and DNS probes from inside the fork's sealed network
/// plus a positive control from outside the fork.
pub fn probe_fork_isolation(
    fork_id: &str,
    runtime: &ForkRuntimeStatus,
) -> Result<IsolationProbeReport, ForkError> {
    #[cfg(target_os = "linux")]
    {
        let netns = runtime
            .netns_name
            .as_deref()
            .ok_or_else(|| ForkError::IsolationFailed {
                reason: format!("fork `{fork_id}` has no recorded Linux network namespace"),
            })?;
        let nft_table = runtime
            .nft_table
            .as_deref()
            .ok_or_else(|| ForkError::IsolationFailed {
                reason: format!("fork `{fork_id}` has no recorded nftables guard table"),
            })?;

        let dropped_before = read_nft_out_dropped(netns, nft_table)?;

        let tcp_blocked = !probe_in_linux_netns(
            netns,
            "import socket; s=socket.create_connection(('1.1.1.1', 443), timeout=1.5); s.close()",
        );
        let udp_blocked = !probe_in_linux_netns(
            netns,
            "import socket; s=socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.settimeout(1.5); s.sendto(b'\\x00\\x01\\x01\\x00\\x00\\x01\\x00\\x00\\x00\\x00\\x00\\x00\\x07example\\x03com\\x00\\x00\\x01\\x00\\x01', ('8.8.8.8', 53)); s.recvfrom(512)",
        );
        let dns_blocked = !probe_in_linux_netns(
            netns,
            "import socket; socket.setdefaulttimeout(1.5); socket.getaddrinfo('example.com', 80)",
        );

        let dropped_after = read_nft_out_dropped(netns, nft_table)?;
        let positive_control_passed = probe_outside_network();

        Ok(IsolationProbeReport {
            fork_id: fork_id.to_string(),
            isolation_kind: runtime.isolation_kind.clone(),
            tcp_blocked,
            udp_blocked,
            dns_blocked,
            dropped_before: Some(dropped_before),
            dropped_after: Some(dropped_after),
            positive_control_passed,
            details: format!(
                "netns={netns} table={nft_table} out_dropped={dropped_before}->{dropped_after} positive_control={positive_control_passed}"
            ),
        })
    }

    #[cfg(target_os = "macos")]
    {
        let profile =
            runtime
                .seatbelt_profile
                .as_deref()
                .ok_or_else(|| ForkError::IsolationFailed {
                    reason: format!("fork `{fork_id}` has no recorded macOS Seatbelt profile"),
                })?;

        let tcp_blocked = !probe_in_macos_seatbelt(
            profile,
            "import socket; s=socket.create_connection(('1.1.1.1', 443), timeout=1.5); s.close()",
        );
        let udp_blocked = !probe_in_macos_seatbelt(
            profile,
            "import socket; s=socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.settimeout(1.5); s.sendto(b'probe', ('8.8.8.8', 53))",
        );
        let dns_blocked = !probe_in_macos_seatbelt(
            profile,
            "import socket; socket.setdefaulttimeout(1.5); socket.getaddrinfo('example.com', 80)",
        );
        let positive_control_passed = probe_outside_network();

        Ok(IsolationProbeReport {
            fork_id: fork_id.to_string(),
            isolation_kind: runtime.isolation_kind.clone(),
            tcp_blocked,
            udp_blocked,
            dns_blocked,
            dropped_before: None,
            dropped_after: None,
            positive_control_passed,
            details: format!("seatbelt={profile} positive_control={positive_control_passed}"),
        })
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (fork_id, runtime);
        Err(ForkError::IsolationFailed {
            reason: "isolation probes are only implemented on Linux and macOS".to_string(),
        })
    }
}

/// Re-verifies that a Linux fork network namespace still holds its `policy drop` nftables
/// table and zero external interfaces (required after CRIU `--network-lock iptables` restore).
#[cfg(target_os = "linux")]
pub fn verify_linux_netns_guard(netns: &str, nft_table: &str) -> Result<(), ForkError> {
    let nft_out = run_privileged(
        "ip",
        &[
            "netns", "exec", netns, "nft", "list", "table", "inet", nft_table,
        ],
    )?;
    let rules = String::from_utf8_lossy(&nft_out);
    if !rules.contains("policy drop") || !rules.contains("out_dropped") {
        return Err(ForkError::IsolationFailed {
            reason: format!(
                "nftables table `inet {nft_table}` in netns `{netns}` is missing policy drop or out_dropped counter"
            ),
        });
    }

    let links_out = run_privileged("ip", &["netns", "exec", netns, "ip", "-o", "link", "show"])?;
    let links = String::from_utf8_lossy(&links_out);
    for line in links.lines() {
        let ifname = line
            .split(':')
            .nth(1)
            .map(str::trim)
            .unwrap_or("")
            .split('@')
            .next()
            .unwrap_or("");
        if !ifname.is_empty() && ifname != "lo" && ifname != "dummy0" && ifname != "tap0" {
            return Err(ForkError::IsolationFailed {
                reason: format!(
                    "unexpected interface `{ifname}` found inside sealed netns `{netns}`"
                ),
            });
        }
    }
    Ok(())
}

/// Reads the packet count of `counter out_dropped` inside `table inet <nft_table>` of `netns`.
#[cfg(target_os = "linux")]
pub fn read_nft_out_dropped(netns: &str, nft_table: &str) -> Result<u64, ForkError> {
    let out = run_privileged(
        "ip",
        &[
            "netns",
            "exec",
            netns,
            "nft",
            "list",
            "counter",
            "inet",
            nft_table,
            "out_dropped",
        ],
    )?;
    let text = String::from_utf8_lossy(&out);
    let tokens: Vec<&str> = text.split_whitespace().collect();
    for pair in tokens.windows(2) {
        if pair[0] == "packets" {
            if let Ok(val) = pair[1].parse::<u64>() {
                return Ok(val);
            }
        }
    }
    Err(ForkError::IsolationFailed {
        reason: format!("could not parse out_dropped packet count from `{text}`"),
    })
}

#[cfg(target_os = "linux")]
fn seal_linux_netns(fork_id: &str) -> Result<SealedNetworkHandle, ForkError> {
    let (netns, nft_table) = derive_isolation_names(fork_id);

    // Clear any stale namespace with the same deterministic name before creating.
    let _ = run_privileged("ip", &["netns", "del", &netns]);

    run_privileged("ip", &["netns", "add", &netns]).map_err(|e| ForkError::IsolationFailed {
        reason: format!("failed to create Linux network namespace `{netns}` (requires root or passwordless sudo): {e}"),
    })?;

    let setup_res = (|| -> Result<(), ForkError> {
        run_privileged(
            "ip",
            &["netns", "exec", &netns, "ip", "link", "set", "lo", "up"],
        )?;
        // A bit-bucket `dummy0` default route causes non-loopback packets to enter the
        // `nftables` `output` hook and hit `counter name out_dropped drop` instead of
        // short-circuiting with ENETUNREACH before netfilter, while having zero external path.
        run_privileged(
            "ip",
            &[
                "netns", "exec", &netns, "ip", "link", "add", "dummy0", "type", "dummy",
            ],
        )?;
        run_privileged(
            "ip",
            &[
                "netns",
                "exec",
                &netns,
                "ip",
                "addr",
                "add",
                "169.254.254.1/30",
                "dev",
                "dummy0",
            ],
        )?;
        run_privileged(
            "ip",
            &["netns", "exec", &netns, "ip", "link", "set", "dummy0", "up"],
        )?;
        run_privileged(
            "ip",
            &[
                "netns",
                "exec",
                &netns,
                "ip",
                "route",
                "add",
                "default",
                "via",
                "169.254.254.2",
                "dev",
                "dummy0",
            ],
        )?;

        let nft_rules = format!(
            "table inet {nft_table} {{\n\
               counter out_dropped {{\n\
                 packets 0 bytes 0\n\
               }}\n\
               chain input {{\n\
                 type filter hook input priority 0; policy drop;\n\
                 iif \"lo\" accept\n\
               }}\n\
               chain output {{\n\
                 type filter hook output priority 0; policy drop;\n\
                 oif \"lo\" accept\n\
                 counter name out_dropped drop\n\
               }}\n\
               chain forward {{\n\
                 type filter hook forward priority 0; policy drop;\n\
               }}\n\
             }}\n"
        );
        run_privileged_stdin(
            "ip",
            &["netns", "exec", &netns, "nft", "-f", "-"],
            nft_rules.as_bytes(),
        )?;

        verify_linux_netns_guard(&netns, &nft_table)?;
        Ok(())
    })();

    if let Err(err) = setup_res {
        let _ = run_privileged("ip", &["netns", "del", &netns]);
        return Err(err);
    }

    Ok(SealedNetworkHandle {
        isolation_kind: "linux_netns_nftables".to_string(),
        netns_name: Some(netns),
        nft_table: Some(nft_table),
        seatbelt_profile: None,
        private_tmp_dir: None,
        verified: true,
    })
}

#[cfg(target_os = "macos")]
fn seal_macos_seatbelt(
    fork_id: &str,
    fork_dir: &Path,
    options: &SealedNetworkOptions,
) -> Result<SealedNetworkHandle, ForkError> {
    use std::os::unix::fs::PermissionsExt;

    let sandbox_exec = Path::new("/usr/bin/sandbox-exec");
    if !sandbox_exec.exists() {
        return Err(ForkError::IsolationFailed {
            reason: "macOS `/usr/bin/sandbox-exec` not found; cannot seal fork network".to_string(),
        });
    }

    let canonical_fork_dir =
        fs::canonicalize(fork_dir).map_err(|e| ForkError::io_at(fork_dir, e))?;

    // Store Seatbelt profile and per-fork private tmpdir strictly OUTSIDE writable `fork_dir`
    // in a host-owned `0o700` runtime directory so sandboxed workloads cannot tamper with it.
    let host_runtime_root = if let Some(ref state_dir) = options.state_dir {
        state_dir.join("seatbelt")
    } else {
        // SAFETY: `geteuid` is an async-signal-safe POSIX getter with no preconditions.
        let uid = unsafe { libc::geteuid() };
        std::env::temp_dir().join(format!("forgeway-seatbelt-{uid}"))
    };
    fs::create_dir_all(&host_runtime_root).map_err(|e| ForkError::io_at(&host_runtime_root, e))?;
    fs::set_permissions(&host_runtime_root, fs::Permissions::from_mode(0o700))
        .map_err(|e| ForkError::io_at(&host_runtime_root, e))?;

    let (base_name, _) = derive_isolation_names(fork_id);
    let mut path_hasher = Sha256::new();
    path_hasher.update(canonical_fork_dir.to_string_lossy().as_bytes());
    let path_tag = &hex::encode(path_hasher.finalize())[..8];
    let stem = format!("{base_name}-{path_tag}");

    let profile_path = host_runtime_root.join(format!("{stem}.sb"));
    let private_tmp_dir = host_runtime_root.join(format!("tmp-{stem}"));
    fs::create_dir_all(&private_tmp_dir).map_err(|e| ForkError::io_at(&private_tmp_dir, e))?;
    fs::set_permissions(&private_tmp_dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| ForkError::io_at(&private_tmp_dir, e))?;
    let canonical_tmp_dir =
        fs::canonicalize(&private_tmp_dir).map_err(|e| ForkError::io_at(&private_tmp_dir, e))?;

    let profile = render_macos_seatbelt_profile_with_reads(
        &canonical_fork_dir,
        &canonical_tmp_dir,
        &options.extra_read_dirs,
        &options.allowed_loopback_ports,
    )?;
    crate::storage::write_host_private_file(&profile_path, profile.as_bytes())?;

    // Actively verify the Seatbelt profile runs cleanly and blocks non-loopback egress.
    let ok_check = Command::new(sandbox_exec)
        .arg("-f")
        .arg(&profile_path)
        .arg("/usr/bin/true")
        .status()
        .map_err(|e| {
            let _ = fs::remove_file(&profile_path);
            let _ = fs::remove_dir_all(&private_tmp_dir);
            ForkError::IsolationFailed {
                reason: format!("failed to execute sandbox-exec verification: {e}"),
            }
        })?;
    if !ok_check.success() {
        let _ = fs::remove_file(&profile_path);
        let _ = fs::remove_dir_all(&private_tmp_dir);
        return Err(ForkError::IsolationFailed {
            reason: "macOS Seatbelt profile rejected basic process execution".to_string(),
        });
    }

    let blocked = !probe_in_macos_seatbelt(
        &profile_path.to_string_lossy(),
        "import socket; s=socket.create_connection(('1.1.1.1', 443), timeout=1.0); s.close()",
    );
    if !blocked {
        let _ = fs::remove_file(&profile_path);
        let _ = fs::remove_dir_all(&private_tmp_dir);
        return Err(ForkError::IsolationFailed {
            reason: "macOS Seatbelt verification probe was not blocked from reaching 1.1.1.1:443"
                .to_string(),
        });
    }

    Ok(SealedNetworkHandle {
        isolation_kind: "macos_seatbelt".to_string(),
        netns_name: None,
        nft_table: None,
        seatbelt_profile: Some(profile_path),
        private_tmp_dir: Some(canonical_tmp_dir),
        verified: true,
    })
}

#[cfg(target_os = "linux")]
fn probe_in_linux_netns(netns: &str, python_snippet: &str) -> bool {
    use std::process::Stdio;
    let mut cmd = privileged_command("ip");
    cmd.args(["netns", "exec", netns, "python3", "-c", python_snippet])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.status().is_ok_and(|s| s.success())
}

#[cfg(target_os = "macos")]
fn probe_in_macos_seatbelt(profile_path: &str, python_snippet: &str) -> bool {
    use std::process::Stdio;
    Command::new("/usr/bin/sandbox-exec")
        .arg("-f")
        .arg(profile_path)
        .args(["python3", "-c", python_snippet])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn probe_outside_network() -> bool {
    // Positive control from outside the fork boundary: attempt TCP connect to 1.1.1.1:443
    // with a short timeout (succeeds whenever the host has outbound internet access).
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;
    let addr: SocketAddr = "1.1.1.1:443".parse().expect("valid IPv4 socket addr");
    TcpStream::connect_timeout(&addr, Duration::from_secs(3)).is_ok()
}

/// Builds a `Command` that executes `bin` directly when already root, or via `sudo -n`
/// when unprivileged on Linux.
#[cfg(target_os = "linux")]
pub fn privileged_command(bin: &str) -> Command {
    if is_effective_root() {
        Command::new(bin)
    } else {
        let mut cmd = Command::new("sudo");
        cmd.arg("-n").arg(bin);
        cmd
    }
}

#[cfg(target_os = "linux")]
pub fn is_effective_root() -> bool {
    // Check UID via `/proc/self/status` without unsafe FFI.
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("Uid:"))
                .and_then(|l| l.split_whitespace().nth(2))
                .map(|euid| euid == "0")
        })
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn run_privileged(bin: &str, args: &[&str]) -> Result<Vec<u8>, ForkError> {
    let output =
        privileged_command(bin)
            .args(args)
            .output()
            .map_err(|e| ForkError::IsolationFailed {
                reason: format!("failed to spawn `{bin} {}`: {e}", args.join(" ")),
            })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(ForkError::IsolationFailed {
            reason: format!(
                "`{bin} {}` exited {:?}: {stderr}",
                args.join(" "),
                output.status.code()
            ),
        });
    }
    Ok(output.stdout)
}

#[cfg(target_os = "linux")]
fn run_privileged_stdin(
    bin: &str,
    args: &[&str],
    stdin_bytes: &[u8],
) -> Result<Vec<u8>, ForkError> {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = privileged_command(bin)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| ForkError::IsolationFailed {
            reason: format!("failed to spawn `{bin} {}`: {e}", args.join(" ")),
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(stdin_bytes)
            .map_err(|e| ForkError::IsolationFailed {
                reason: format!("failed writing stdin to `{bin}`: {e}"),
            })?;
    }
    let output = child
        .wait_with_output()
        .map_err(|e| ForkError::IsolationFailed {
            reason: format!("failed waiting on `{bin}`: {e}"),
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(ForkError::IsolationFailed {
            reason: format!(
                "`{bin} {}` exited {:?}: {stderr}",
                args.join(" "),
                output.status.code()
            ),
        });
    }
    Ok(output.stdout)
}
