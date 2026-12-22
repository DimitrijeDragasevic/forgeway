use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use clap::Args;
use mf_browser::discover_chromium_binary;
use mf_cloud::{locate_engine_binary, IacEngineKind};
use mf_fork::detect_filesystem_type;
use mf_telemetry::detect_host_hardware_profile;
use serde::Serialize;

#[derive(Debug, Args)]
pub struct DoctorArgs {
    /// Fail with a non-zero exit code if any optional check warns (not just required checks).
    #[arg(long)]
    pub strict: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Ok,
    Warn,
    Error,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorCheck {
    pub id: String,
    pub label: String,
    pub required: bool,
    pub status: CheckStatus,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub ready: bool,
    pub strict_ready: bool,
    pub version: String,
    pub os: String,
    pub arch: String,
    pub root: String,
    pub cpu_model: String,
    pub physical_cores: u32,
    pub logical_cores: u32,
    pub total_ram_gib: f64,
    pub checks: Vec<DoctorCheck>,
}

fn find_in_path(binary: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(meta) = candidate.metadata() {
                    if meta.permissions().mode() & 0o111 != 0 {
                        return Some(candidate);
                    }
                }
            }
            #[cfg(not(unix))]
            {
                return Some(candidate);
            }
        }
    }
    None
}

fn read_first_line_version(bin: &Path, arg: &str) -> Option<String> {
    let out = Command::new(bin).arg(arg).output().ok()?;
    let text = if !out.stdout.is_empty() {
        String::from_utf8_lossy(&out.stdout).into_owned()
    } else {
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(ToOwned::to_owned)
}

fn check_cow_filesystem(root: &Path) -> DoctorCheck {
    let probe_path = if root.exists() {
        root.to_path_buf()
    } else {
        env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    };
    let fs_type = detect_filesystem_type(&probe_path);
    match fs_type.as_deref() {
        Some(fs) if matches!(fs, "apfs" | "btrfs" | "zfs" | "xfs") => DoctorCheck {
            id: "cow_filesystem".to_string(),
            label: "Copy-on-Write filesystem".to_string(),
            required: false,
            status: CheckStatus::Ok,
            detail: format!("detected `{fs}` at {}", probe_path.display()),
            hint: None,
        },
        Some(fs) => DoctorCheck {
            id: "cow_filesystem".to_string(),
            label: "Copy-on-Write filesystem".to_string(),
            required: false,
            status: CheckStatus::Warn,
            detail: format!(
                "detected `{fs}` at {} (falls back to full copy instead of instant reflinks)",
                probe_path.display()
            ),
            hint: Some(if cfg!(target_os = "macos") {
                "Run Makefast on an APFS volume for millisecond CoW forks.".to_string()
            } else {
                "Use an XFS (reflink=1), Btrfs, or ZFS volume for millisecond CoW forks."
                    .to_string()
            }),
        },
        None => DoctorCheck {
            id: "cow_filesystem".to_string(),
            label: "Copy-on-Write filesystem".to_string(),
            required: false,
            status: CheckStatus::Warn,
            detail: format!(
                "could not detect filesystem type at {}",
                probe_path.display()
            ),
            hint: Some(
                "Makefast will fall back to standard directory copies if CoW is unavailable."
                    .to_string(),
            ),
        },
    }
}

fn check_os_sandbox() -> DoctorCheck {
    if cfg!(target_os = "macos") {
        let seatbelt = Path::new("/usr/bin/sandbox-exec");
        if seatbelt.is_file() {
            DoctorCheck {
                id: "sandbox".to_string(),
                label: "OS process sandbox".to_string(),
                required: true,
                status: CheckStatus::Ok,
                detail: "macOS Seatbelt (/usr/bin/sandbox-exec)".to_string(),
                hint: None,
            }
        } else {
            DoctorCheck {
                id: "sandbox".to_string(),
                label: "OS process sandbox".to_string(),
                required: true,
                status: CheckStatus::Error,
                detail: "/usr/bin/sandbox-exec not found".to_string(),
                hint: Some(
                    "macOS Seatbelt is required for network-denied agent and compare sandboxes."
                        .to_string(),
                ),
            }
        }
    } else if cfg!(target_os = "linux") {
        let Some(bwrap) = find_in_path("bwrap") else {
            return DoctorCheck {
                id: "sandbox".to_string(),
                label: "OS process sandbox".to_string(),
                required: true,
                status: CheckStatus::Error,
                detail: "`bwrap` (bubblewrap) not found in PATH".to_string(),
                hint: Some("Install bubblewrap: `sudo apt-get install -y bubblewrap` (or distro equivalent).".to_string()),
            };
        };
        let apparmor_restricted =
            std::fs::read_to_string("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
                .ok()
                .map(|v| v.trim() == "1")
                .unwrap_or(false);
        if apparmor_restricted {
            DoctorCheck {
                id: "sandbox".to_string(),
                label: "OS process sandbox".to_string(),
                required: true,
                status: CheckStatus::Warn,
                detail: format!(
                    "found {} but kernel.apparmor_restrict_unprivileged_userns=1",
                    bwrap.display()
                ),
                hint: Some(
                    "Ubuntu 24.04+ restricts unprivileged user namespaces; allow bubblewrap with `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0`."
                        .to_string(),
                ),
            }
        } else {
            let ver = read_first_line_version(&bwrap, "--version")
                .unwrap_or_else(|| bwrap.display().to_string());
            DoctorCheck {
                id: "sandbox".to_string(),
                label: "OS process sandbox".to_string(),
                required: true,
                status: CheckStatus::Ok,
                detail: format!("{ver} ({})", bwrap.display()),
                hint: None,
            }
        }
    } else {
        DoctorCheck {
            id: "sandbox".to_string(),
            label: "OS process sandbox".to_string(),
            required: true,
            status: CheckStatus::Error,
            detail: format!("unsupported OS `{}` for native isolation", env::consts::OS),
            hint: Some("Use Linux or macOS (or WSL2 Linux on Windows).".to_string()),
        }
    }
}

fn check_network_isolation() -> DoctorCheck {
    if cfg!(target_os = "macos") {
        DoctorCheck {
            id: "network_isolation".to_string(),
            label: "Sealed fork networking".to_string(),
            required: false,
            status: CheckStatus::Ok,
            detail: "macOS Seatbelt loopback-only / deny-network profiles".to_string(),
            hint: None,
        }
    } else if cfg!(target_os = "linux") {
        let ip = find_in_path("ip");
        let nft = find_in_path("nft");
        match (ip, nft) {
            (Some(ip_p), Some(nft_p)) => DoctorCheck {
                id: "network_isolation".to_string(),
                label: "Sealed fork networking".to_string(),
                required: false,
                status: CheckStatus::Ok,
                detail: format!("ip ({}) + nft ({})", ip_p.display(), nft_p.display()),
                hint: None,
            },
            (ip_opt, nft_opt) => {
                let mut missing = Vec::new();
                if ip_opt.is_none() {
                    missing.push("ip (iproute2)");
                }
                if nft_opt.is_none() {
                    missing.push("nft (nftables)");
                }
                DoctorCheck {
                    id: "network_isolation".to_string(),
                    label: "Sealed fork networking".to_string(),
                    required: false,
                    status: CheckStatus::Warn,
                    detail: format!("missing {}", missing.join(", ")),
                    hint: Some(
                        "Install Linux network-namespace tools for sealed forks: `sudo apt-get install -y iproute2 nftables`."
                            .to_string(),
                    ),
                }
            }
        }
    } else {
        DoctorCheck {
            id: "network_isolation".to_string(),
            label: "Sealed fork networking".to_string(),
            required: false,
            status: CheckStatus::Warn,
            detail: "network namespace isolation requires Linux or macOS".to_string(),
            hint: None,
        }
    }
}

fn check_postgres() -> DoctorCheck {
    let pg_ctl = find_in_path("pg_ctl").or_else(|| {
        // Check standard Debian/Ubuntu and Homebrew PostgreSQL paths.
        let candidates = [
            "/usr/lib/postgresql/17/bin/pg_ctl",
            "/usr/lib/postgresql/16/bin/pg_ctl",
            "/usr/lib/postgresql/15/bin/pg_ctl",
            "/opt/homebrew/opt/postgresql@16/bin/pg_ctl",
            "/opt/homebrew/opt/postgresql@17/bin/pg_ctl",
            "/opt/homebrew/bin/pg_ctl",
        ];
        candidates.iter().map(PathBuf::from).find(|p| p.is_file())
    });
    match pg_ctl {
        Some(p) => {
            let ver =
                read_first_line_version(&p, "--version").unwrap_or_else(|| p.display().to_string());
            DoctorCheck {
                id: "postgres".to_string(),
                label: "PostgreSQL (live DB forks & lock proofs)".to_string(),
                required: false,
                status: CheckStatus::Ok,
                detail: format!("{ver} ({})", p.display()),
                hint: None,
            }
        }
        None => DoctorCheck {
            id: "postgres".to_string(),
            label: "PostgreSQL (live DB forks & lock proofs)".to_string(),
            required: false,
            status: CheckStatus::Warn,
            detail:
                "`pg_ctl` not found (optional unless proving Postgres migrations or forking PGDATA)"
                    .to_string(),
            hint: Some(if cfg!(target_os = "macos") {
                "Install PostgreSQL: `brew install postgresql@16`.".to_string()
            } else {
                "Install PostgreSQL: `sudo apt-get install -y postgresql postgresql-contrib`."
                    .to_string()
            }),
        },
    }
}

fn check_iac_engines() -> DoctorCheck {
    let tofu = locate_engine_binary(IacEngineKind::OpenTofu, None).ok();
    let tf = locate_engine_binary(IacEngineKind::Terraform, None).ok();
    match (tofu, tf) {
        (Some(t), Some(tf_p)) => DoctorCheck {
            id: "iac_engine".to_string(),
            label: "OpenTofu / Terraform (optional for `plan` / `platform up`)".to_string(),
            required: false,
            status: CheckStatus::Ok,
            detail: format!("tofu ({}), terraform ({})", t.display(), tf_p.display()),
            hint: None,
        },
        (Some(t), None) => DoctorCheck {
            id: "iac_engine".to_string(),
            label: "OpenTofu / Terraform (optional for `plan` / `platform up`)".to_string(),
            required: false,
            status: CheckStatus::Ok,
            detail: format!("tofu ({})", t.display()),
            hint: None,
        },
        (None, Some(tf_p)) => DoctorCheck {
            id: "iac_engine".to_string(),
            label: "OpenTofu / Terraform (optional for `plan` / `platform up`)".to_string(),
            required: false,
            status: CheckStatus::Ok,
            detail: format!("terraform ({})", tf_p.display()),
            hint: None,
        },
        (None, None) => DoctorCheck {
            id: "iac_engine".to_string(),
            label: "OpenTofu / Terraform (optional for `plan` / `platform up`)".to_string(),
            required: false,
            status: CheckStatus::Warn,
            detail: "neither `tofu` nor `terraform` found in PATH".to_string(),
            hint: Some("Optional: install OpenTofu (`brew install opentofu` or https://opentofu.org/docs/intro/install/) to use IaC plans.".to_string()),
        },
    }
}

fn check_browser() -> DoctorCheck {
    match discover_chromium_binary(None) {
        Some(path) => DoctorCheck {
            id: "browser".to_string(),
            label: "Headless Chrome / Chromium (optional for screenshot diffs)".to_string(),
            required: false,
            status: CheckStatus::Ok,
            detail: path.display().to_string(),
            hint: None,
        },
        None => DoctorCheck {
            id: "browser".to_string(),
            label: "Headless Chrome / Chromium (optional for screenshot diffs)".to_string(),
            required: false,
            status: CheckStatus::Warn,
            detail: "no Chrome, Chromium, or Playwright browser detected".to_string(),
            hint: Some(
                "Optional: install Chrome/Chromium, run `npx playwright install chromium`, or set `MAKEFAST_CHROME_BIN`."
                    .to_string(),
            ),
        },
    }
}

pub fn build_doctor_report(root: &Path) -> DoctorReport {
    let hw = detect_host_hardware_profile();
    let mut checks = Vec::new();

    match find_in_path("git") {
        Some(git) => {
            let ver = read_first_line_version(&git, "--version")
                .unwrap_or_else(|| git.display().to_string());
            checks.push(DoctorCheck {
                id: "git".to_string(),
                label: "Git".to_string(),
                required: true,
                status: CheckStatus::Ok,
                detail: ver,
                hint: None,
            });
        }
        None => checks.push(DoctorCheck {
            id: "git".to_string(),
            label: "Git".to_string(),
            required: true,
            status: CheckStatus::Error,
            detail: "`git` not found in PATH".to_string(),
            hint: Some(
                "Install git so Makefast can compare baseline and candidate branches.".to_string(),
            ),
        }),
    }

    checks.push(check_cow_filesystem(root));
    checks.push(check_os_sandbox());
    checks.push(check_network_isolation());
    checks.push(check_postgres());
    checks.push(check_iac_engines());
    checks.push(check_browser());

    let ready = checks
        .iter()
        .all(|c| !c.required || c.status != CheckStatus::Error);
    let strict_ready = checks.iter().all(|c| c.status == CheckStatus::Ok);

    DoctorReport {
        ready,
        strict_ready,
        version: env!("CARGO_PKG_VERSION").to_string(),
        os: hw.os,
        arch: hw.arch,
        root: root.display().to_string(),
        cpu_model: hw.cpu_model,
        physical_cores: hw.physical_cores,
        logical_cores: hw.logical_cores,
        total_ram_gib: hw.total_ram_gib,
        checks,
    }
}

pub fn run_doctor_command(root: &Path, args: DoctorArgs, json: bool) -> anyhow::Result<ExitCode> {
    let report = build_doctor_report(root);

    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "Makefast {} Doctor ({} {}, {} cores / {:.1} GiB RAM)",
            report.version, report.os, report.arch, report.logical_cores, report.total_ram_gib
        );
        println!("Root: {}", report.root);
        println!();
        for check in &report.checks {
            let badge = match check.status {
                CheckStatus::Ok => "OK  ",
                CheckStatus::Warn => "WARN",
                CheckStatus::Error => "FAIL",
            };
            let req = if check.required { "" } else { " [optional]" };
            println!("[{badge}] {}{req}: {}", check.label, check.detail);
            if let Some(hint) = &check.hint {
                println!("       -> {hint}");
            }
        }
        println!();
        if report.ready {
            if report.strict_ready {
                println!("All core and optional checks passed.");
            } else {
                println!(
                    "Core Makefast runtime is ready (some optional integrations are unavailable)."
                );
            }
        } else {
            println!("Core Makefast prerequisites are missing; see FAIL items above.");
        }
    }

    let ok = if args.strict {
        report.strict_ready
    } else {
        report.ready
    };
    Ok(if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}
