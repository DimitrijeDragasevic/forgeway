//! Network-denied OS sandbox command builder (`Seatbelt`, `bubblewrap`, `microVM`)
//! and credential environment scrubber (`product-plan.md §3.3`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use fw_fork::ShadowMasker;
use fw_protocol::AgentSandboxBackend;
use serde::{Deserialize, Serialize};

use crate::quarantine::generate_csprng_nonce_hex16;
use crate::AgentError;

/// Exact allowlist of safe locale, terminal, filesystem-temp, and compiler toolchain
/// environment variables permitted inside an isolated agent sandbox.
const SAFE_EXACT_ENV_VARS: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TERM",
    "COLORTERM",
    "NO_COLOR",
    "CLICOLOR",
    "FORCE_COLOR",
    "TZ",
    "TMPDIR",
    "TMP",
    "TEMP",
    "LANG",
    "CARGO_HOME",
    "CARGO_TARGET_DIR",
    "CARGO_BUILD_JOBS",
    "CARGO_TERM_COLOR",
    "CARGO_INCREMENTAL",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "RUSTFLAGS",
    "RUSTDOCFLAGS",
    "RUST_BACKTRACE",
    "RUST_LOG",
    "GOPATH",
    "GOROOT",
    "GOCACHE",
    "GOMODCACHE",
    "GOFLAGS",
    "NODE_ENV",
    "PYTHONPATH",
    "PYTHONDONTWRITEBYTECODE",
    "VIRTUAL_ENV",
    "CC",
    "CXX",
    "AR",
    "CFLAGS",
    "CXXFLAGS",
    "LDFLAGS",
    "PKG_CONFIG_PATH",
    "SOURCE_DATE_EPOCH",
    "PORT",
    "HOST",
    "RAYON_NUM_THREADS",
    "GOMAXPROCS",
    "TOKIO_WORKER_THREADS",
    "UV_THREADPOOL_SIZE",
    "OMP_NUM_THREADS",
    "MALLOC_ARENA_MAX",
    "NODE_OPTIONS",
    "PYTHONMALLOC",
    "FORGEWAY_FORK_ID",
    "FORGEWAY_SANDBOX",
    "FORGEWAY_CPUPROF_DIR",
    "FORGEWAY_WORKLOAD_LABEL",
    "OTEL_EXPORTER_OTLP_ENDPOINT",
    "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
    "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT",
    "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT",
    "OTEL_EXPORTER_OTLP_PROTOCOL",
    "OTEL_SERVICE_NAME",
    "OTEL_RESOURCE_ATTRIBUTES",
    "OTEL_TRACES_EXPORTER",
    "OTEL_METRICS_EXPORTER",
    "OTEL_LOGS_EXPORTER",
    "OTEL_TRACES_SAMPLER",
    "OTEL_BSP_SCHEDULE_DELAY",
];

/// Hard-denied credential, cloud, cluster, SSH, git-host, and LLM environment
/// variable prefixes (`product-plan.md §3.3`).
const DENIED_ENV_PREFIXES: &[&str] = &[
    "AWS_",
    "GOOGLE_",
    "GCLOUD_",
    "CLOUDSDK_",
    "AZURE_",
    "ARM_",
    "KUBE",
    "GITHUB_",
    "GH_",
    "GITLAB_",
    "BITBUCKET_",
    "ANTHROPIC_",
    "OPENAI_",
    "GEMINI_",
    "VERTEX_",
    "BEDROCK_",
    "COHERE_",
    "MISTRAL_",
    "SSH_",
    "GPG_",
    "GNUPG",
    "DOCKER_",
    "VAULT_",
    "TF_VAR_",
    "PULUMI_",
    "STRIPE_",
    "DATADOG_",
    "DD_",
    "PAGERDUTY_",
    "SENTRY_",
    "SLACK_",
    "CARGO_REGISTR",
    "NPM_CONFIG_AUTH",
];

/// Hard-denied substrings anywhere in an environment variable name.
const DENIED_ENV_SUBSTRINGS: &[&str] = &[
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "CREDENTIAL",
    "API_KEY",
    "APIKEY",
    "PRIVATE_KEY",
    "ACCESS_KEY",
    "AUTH",
    "COOKIE",
    "SESSION_KEY",
];

/// Explicit network boundary policy enforced by an OS sandbox execution plan.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxNetworkPolicy {
    /// Blocks all network bind, inbound, and outbound operations (default for all builds & tests).
    #[default]
    DenyAll,
    /// Blocks all external internet egress while permitting 127.0.0.1 / localhost bind and traffic
    /// strictly on `port` so Forgeway can benchmark local ephemeral HTTP servers inside the sandbox.
    LoopbackOnly { port: u16 },
}

/// Prepared OS-level sandbox command plan with network egress strictly disabled
/// (or restricted to a single loopback port) and all host/cloud/LLM credentials scrubbed from `env`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxCommandPlan {
    pub backend: AgentSandboxBackend,
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub seatbelt_profile: Option<String>,
    pub network_denied: bool,
}

/// Allowlists safe locale, `PATH`, and toolchain environment variables while
/// unconditionally stripping all cloud, cluster, SSH, git-host, and LLM secret
/// environment variables (`AWS_*`, `GOOGLE_*`, `GCLOUD_*`, `AZURE_*`, `KUBECONFIG`,
/// `GITHUB_TOKEN`, `GH_TOKEN`, `GITLAB_TOKEN`, `ANTHROPIC_*`, `OPENAI_*`, `SSH_*`,
/// `DOCKER_*`, `VAULT_*`, and any raw secret values).
pub fn scrub_environment_for_agent<I, K, V>(vars: I) -> BTreeMap<String, String>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let value_masker = ShadowMasker::new("fw-agent-env-value-guard");
    let mut clean = BTreeMap::new();

    for (raw_key, raw_val) in vars {
        let key = raw_key.as_ref().trim();
        let val = raw_val.as_ref();

        if key.is_empty() || key.contains('=') || key.contains('\0') || val.contains('\0') {
            continue;
        }

        if !is_allowed_env_key(key) {
            continue;
        }

        // Defense-in-depth: even for an allowlisted variable name (e.g. RUSTFLAGS),
        // drop the entry if its value embeds a recognizable secret/token.
        let (_, _, secrets_found) = value_masker.mask_str(val);
        if secrets_found > 0 {
            continue;
        }

        clean.insert(key.to_string(), val.to_string());
    }

    clean
}

/// Builds a network-denied OS sandbox execution plan rooted at `worktree_dir`.
///
/// Rejects non-existent, non-directory, or symlinked `worktree_dir` paths before
/// constructing backend-specific isolation flags.
pub fn build_sandbox_command(
    backend: AgentSandboxBackend,
    worktree_dir: &Path,
    inner_cmd: &[String],
    raw_env: &BTreeMap<String, String>,
) -> Result<SandboxCommandPlan, AgentError> {
    build_sandbox_command_with_policy(
        backend,
        worktree_dir,
        inner_cmd,
        raw_env,
        SandboxNetworkPolicy::DenyAll,
    )
}

/// Builds an OS sandbox execution plan rooted at `worktree_dir` under an explicit
/// [`SandboxNetworkPolicy`] (`DenyAll` or `LoopbackOnly { port }`).
pub fn build_sandbox_command_with_policy(
    backend: AgentSandboxBackend,
    worktree_dir: &Path,
    inner_cmd: &[String],
    raw_env: &BTreeMap<String, String>,
    policy: SandboxNetworkPolicy,
) -> Result<SandboxCommandPlan, AgentError> {
    if inner_cmd.is_empty() || inner_cmd[0].trim().is_empty() {
        return Err(AgentError::InvalidSandboxCommand(
            "inner command must contain at least one non-empty executable".to_string(),
        ));
    }
    if inner_cmd.iter().any(|arg| arg.contains('\0')) {
        return Err(AgentError::InvalidSandboxCommand(
            "inner command arguments must not contain NUL bytes".to_string(),
        ));
    }
    if let SandboxNetworkPolicy::LoopbackOnly { port } = policy {
        if port == 0 {
            return Err(AgentError::InvalidSandboxCommand(
                "LoopbackOnly sandbox policy requires a non-zero port".to_string(),
            ));
        }
    }

    let canonical_wt = validate_and_canonicalize_worktree(worktree_dir)?;
    let mut env = scrub_environment_for_agent(raw_env);
    if let SandboxNetworkPolicy::LoopbackOnly { port } = policy {
        env.insert("PORT".to_string(), port.to_string());
        env.insert("HOST".to_string(), "127.0.0.1".to_string());
    }
    let network_denied = matches!(policy, SandboxNetworkPolicy::DenyAll);

    match backend {
        AgentSandboxBackend::MacosSeatbelt => {
            let sensitive_homes = collect_sensitive_home_dirs(&canonical_wt, raw_env);
            let (extra_read_dirs, cargo_homes) =
                collect_safe_toolchain_read_dirs(&env, &sensitive_homes);
            // Preserve the host's installed `RUSTUP_HOME` before `HOME` is redirected to
            // `private_tmp`, so offline `cargo` / `rustc` inside Seatbelt never attempts to
            // re-download toolchains from the network.
            if !env.contains_key("RUSTUP_HOME") {
                if let Some(rustup_dir) = extra_read_dirs
                    .iter()
                    .find(|d| d.ends_with("/.rustup") && Path::new(d).is_dir())
                {
                    env.insert("RUSTUP_HOME".to_string(), rustup_dir.clone());
                }
            }
            let private_tmp = allocate_seatbelt_private_tmp_path()?;
            normalize_seatbelt_temp_env(&mut env, &private_tmp);
            let profile = render_seatbelt_profile_with_policy(
                &canonical_wt,
                &private_tmp,
                &extra_read_dirs,
                &cargo_homes,
                &sensitive_homes,
                policy,
            );
            let mut args = Vec::with_capacity(3 + inner_cmd.len());
            args.push("-p".to_string());
            args.push(profile.clone());
            args.push("--".to_string());
            args.extend(inner_cmd.iter().cloned());

            Ok(SandboxCommandPlan {
                backend,
                program: "/usr/bin/sandbox-exec".to_string(),
                args,
                env,
                seatbelt_profile: Some(profile),
                network_denied,
            })
        }
        AgentSandboxBackend::LinuxBubblewrap => {
            env.insert("HOME".to_string(), "/tmp".to_string());
            env.insert("TMPDIR".to_string(), "/tmp".to_string());
            env.insert("TMP".to_string(), "/tmp".to_string());
            env.insert("TEMP".to_string(), "/tmp".to_string());

            // Keep `plan.env` consistent with `MacosSeatbelt` (scrubbed caller env + synthetic
            // temp/home vars), while tuning the concrete `--setenv` map passed to `bwrap` so
            // read-only toolchain mounts (`~/.cargo/bin`, `~/.rustup`, `/opt`, etc.) and writable
            // `/tmp` caches work seamlessly under `HOME=/tmp`.
            let sensitive_homes = collect_sensitive_home_dirs(&canonical_wt, raw_env);
            let (extra_read_dirs, cargo_homes) =
                collect_safe_toolchain_read_dirs(&env, &sensitive_homes);

            let mut bwrap_env = env.clone();
            // Inside bubblewrap only `/usr`, `/bin`, `/lib`, `/lib64`, `/opt`, safe toolchain
            // dirs, and `/workspace` are mounted, so ensure standard Linux system bin dirs are
            // present when the caller ran under a restricted `env -i` PATH lacking `/usr/bin`.
            let mut path_entries: Vec<String> = bwrap_env
                .get("PATH")
                .map(|p| {
                    p.split(':')
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            if !path_entries.iter().any(|p| p == "/usr/bin") {
                for sys_dir in ["/usr/local/bin", "/usr/bin", "/bin"] {
                    if !path_entries.iter().any(|p| p == sys_dir) {
                        path_entries.push(sys_dir.to_string());
                    }
                }
                bwrap_env.insert("PATH".to_string(), path_entries.join(":"));
            }

            // `HOME` is rewritten to `/tmp` inside `bwrap`, so point `RUSTUP_HOME` at the host's
            // read-only mounted rustup directory when present, and keep mutable caches (`CARGO_HOME`,
            // `GOCACHE`) inside writable `/tmp`.
            if !bwrap_env.contains_key("RUSTUP_HOME") {
                let host_rustup = std::env::var("RUSTUP_HOME").ok().or_else(|| {
                    sensitive_homes
                        .iter()
                        .map(|h| format!("{h}/.rustup"))
                        .find(|p| Path::new(p).is_dir())
                });
                if let Some(rustup_dir) = host_rustup {
                    if let Ok(canon) = fs::canonicalize(&rustup_dir) {
                        if let Some(s) = canon.to_str() {
                            let clean = s.trim_end_matches('/');
                            if is_safe_sbpl_path(clean)
                                && !is_disallowed_toolchain_dir(clean, &sensitive_homes)
                            {
                                bwrap_env.insert("RUSTUP_HOME".to_string(), clean.to_string());
                            }
                        }
                    }
                }
            }
            if let Some(ch) = bwrap_env.get("CARGO_HOME") {
                if !ch.starts_with("/tmp/") && ch != "/tmp" {
                    bwrap_env.insert("CARGO_HOME".to_string(), "/tmp/.cargo".to_string());
                }
            }
            if let Some(gc) = bwrap_env.get("GOCACHE") {
                if !gc.starts_with("/tmp/") && gc != "/tmp" {
                    bwrap_env.insert("GOCACHE".to_string(), "/tmp/.cache/go-build".to_string());
                }
            }

            // Collect read-only host toolchain mounts (e.g. `~/.cargo/bin`, `~/.rustup`, pyenv/nvm)
            // while never exposing `~/.cargo` root (which may hold `credentials.toml`) or any
            // path already covered by `/usr`, `/bin`, `/lib`, `/lib64`, `/opt`, `/tmp`, or `/workspace`.
            let mut ro_toolchain_mounts: Vec<String> = Vec::new();
            let mut register_ro_mount = |dir: &str| {
                let clean = dir.trim_end_matches('/');
                if !is_safe_sbpl_path(clean)
                    || is_disallowed_toolchain_dir(clean, &sensitive_homes)
                    || !Path::new(clean).exists()
                {
                    return;
                }
                if clean == "/usr"
                    || clean.starts_with("/usr/")
                    || clean == "/bin"
                    || clean.starts_with("/bin/")
                    || clean == "/lib"
                    || clean.starts_with("/lib/")
                    || clean == "/lib64"
                    || clean.starts_with("/lib64/")
                    || clean == "/opt"
                    || clean.starts_with("/opt/")
                    || clean == "/etc/alternatives"
                    || clean.starts_with("/etc/alternatives/")
                    || clean == "/proc"
                    || clean.starts_with("/proc/")
                    || clean == "/dev"
                    || clean.starts_with("/dev/")
                    || clean == "/tmp"
                    || clean.starts_with("/tmp/")
                    || clean == "/workspace"
                    || clean.starts_with("/workspace/")
                    || clean == canonical_wt
                    || canonical_wt.starts_with(&format!("{clean}/"))
                {
                    return;
                }
                if !ro_toolchain_mounts.iter().any(|existing| existing == clean) {
                    ro_toolchain_mounts.push(clean.to_string());
                }
            };
            for dir in &extra_read_dirs {
                let is_cargo_root = cargo_homes
                    .iter()
                    .any(|ch| dir == ch || dir.starts_with(&format!("{ch}/")));
                if is_cargo_root {
                    let cargo_bin = format!("{}/bin", dir.trim_end_matches('/'));
                    if dir.ends_with("/bin") {
                        register_ro_mount(dir);
                    } else if Path::new(&cargo_bin).is_dir() {
                        register_ro_mount(&cargo_bin);
                    }
                } else {
                    register_ro_mount(dir);
                }
            }
            if let Some(rustup_dir) = bwrap_env.get("RUSTUP_HOME") {
                register_ro_mount(rustup_dir);
            }

            let git_host_path = format!("{canonical_wt}/.git");
            let git_ro_flag = if fs::symlink_metadata(&git_host_path).is_ok() {
                "--ro-bind"
            } else {
                "--ro-bind-try"
            };

            let mut args = Vec::with_capacity(
                52 + bwrap_env.len() * 3 + ro_toolchain_mounts.len() * 3 + inner_cmd.len(),
            );
            if network_denied {
                args.push("--unshare-all".to_string());
                args.push("--unshare-net".to_string());
            } else {
                // `--unshare-all` implies `--unshare-net` in bubblewrap, which would block
                // `LoopbackOnly` local HTTP servers and loopback OTLP receivers. Unshare every
                // other namespace explicitly while keeping loopback reachable.
                args.extend([
                    "--unshare-user".to_string(),
                    "--unshare-ipc".to_string(),
                    "--unshare-pid".to_string(),
                    "--unshare-uts".to_string(),
                    "--unshare-cgroup-try".to_string(),
                ]);
            }
            args.extend([
                "--new-session".to_string(),
                "--die-with-parent".to_string(),
                "--clearenv".to_string(),
            ]);
            for (k, v) in &bwrap_env {
                args.push("--setenv".to_string());
                args.push(k.clone());
                args.push(v.clone());
            }
            args.extend([
                "--ro-bind".to_string(),
                "/usr".to_string(),
                "/usr".to_string(),
                "--ro-bind".to_string(),
                "/bin".to_string(),
                "/bin".to_string(),
                "--ro-bind-try".to_string(),
                "/lib".to_string(),
                "/lib".to_string(),
                "--ro-bind-try".to_string(),
                "/lib64".to_string(),
                "/lib64".to_string(),
                "--ro-bind-try".to_string(),
                "/opt".to_string(),
                "/opt".to_string(),
                "--ro-bind-try".to_string(),
                "/etc/alternatives".to_string(),
                "/etc/alternatives".to_string(),
            ]);
            for mount_dir in &ro_toolchain_mounts {
                args.push("--ro-bind".to_string());
                args.push(mount_dir.clone());
                args.push(mount_dir.clone());
            }
            args.extend([
                "--proc".to_string(),
                "/proc".to_string(),
                "--dev".to_string(),
                "/dev".to_string(),
                "--tmpfs".to_string(),
                "/tmp".to_string(),
                "--bind".to_string(),
                canonical_wt,
                "/workspace".to_string(),
                git_ro_flag.to_string(),
                git_host_path,
                "/workspace/.git".to_string(),
                "--chdir".to_string(),
                "/workspace".to_string(),
                "--".to_string(),
            ]);
            args.extend(inner_cmd.iter().cloned());

            Ok(SandboxCommandPlan {
                backend,
                program: "bwrap".to_string(),
                args,
                env,
                seatbelt_profile: None,
                network_denied,
            })
        }
        AgentSandboxBackend::MicroVm => Err(AgentError::UnsupportedRuntime(
            "MicroVm sandbox backend is not implemented on this host; failing closed instead of spawning an unconfigured microVM runtime".to_string(),
        )),
    }
}

pub(crate) fn is_allowed_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();

    if matches!(
        upper.as_str(),
        "KUBECONFIG" | "DATABASE_URL" | "REDIS_URL" | "PGPASSWORD"
    ) {
        return false;
    }

    if DENIED_ENV_PREFIXES
        .iter()
        .any(|prefix| upper.starts_with(prefix))
    {
        return false;
    }

    if DENIED_ENV_SUBSTRINGS
        .iter()
        .any(|needle| upper.contains(needle))
    {
        return false;
    }

    if upper.starts_with("LC_") && upper.len() > 3 {
        return upper
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    }

    SAFE_EXACT_ENV_VARS.contains(&upper.as_str())
}

/// Selects the native network-denied OS sandbox backend for the current host platform.
pub fn default_host_sandbox_backend() -> AgentSandboxBackend {
    if cfg!(target_os = "macos") {
        AgentSandboxBackend::MacosSeatbelt
    } else if cfg!(target_os = "linux") {
        AgentSandboxBackend::LinuxBubblewrap
    } else {
        AgentSandboxBackend::MicroVm
    }
}

pub(crate) fn normalize_seatbelt_temp_env(env: &mut BTreeMap<String, String>, private_tmp: &str) {
    for temp_key in ["TMPDIR", "TMP", "TEMP", "HOME"] {
        env.insert(temp_key.to_string(), private_tmp.to_string());
    }
}

pub(crate) fn allocate_seatbelt_private_tmp_path() -> Result<String, AgentError> {
    let base_tmp = fs::canonicalize(std::env::temp_dir()).map_err(|e| {
        AgentError::InvalidSandboxCommand(format!(
            "failed canonicalizing system temp directory for sandbox private temp dir: {e}"
        ))
    })?;
    let nonce = generate_csprng_nonce_hex16();
    let candidate = base_tmp.join(format!("fw-sandbox-{nonce}"));
    let candidate_str = candidate
        .to_str()
        .ok_or_else(|| {
            AgentError::InvalidSandboxCommand(
                "sandbox private temp dir path is not valid UTF-8".to_string(),
            )
        })?
        .to_string();
    if !is_safe_sbpl_path(&candidate_str) {
        return Err(AgentError::InvalidSandboxCommand(
            "sandbox private temp dir path contains characters disallowed in Seatbelt profiles"
                .to_string(),
        ));
    }
    Ok(candidate_str)
}

fn is_safe_sbpl_path(path: &str) -> bool {
    !path.is_empty()
        && path.starts_with('/')
        && !path
            .chars()
            .any(|c| matches!(c, '"' | '\\' | '\n' | '\r' | '\0'))
}

const SENSITIVE_HOME_REL_PATHS: &[&str] = &[
    ".ssh",
    ".aws",
    ".kube",
    ".gnupg",
    ".docker",
    ".netrc",
    ".gitconfig",
    "Library/Keychains",
];

const DISALLOWED_TOOLCHAIN_HOME_REL_PATHS: &[&str] = &[
    ".ssh",
    ".aws",
    ".kube",
    ".gnupg",
    ".docker",
    ".config",
    ".forgeway",
    ".netrc",
    ".gitconfig",
    "Library/Keychains",
];

fn collect_sensitive_home_dirs(
    canonical_wt: &str,
    raw_env: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut homes = Vec::new();
    let mut register = |raw: &str| {
        let trimmed = raw.trim().trim_end_matches('/');
        if !is_safe_sbpl_path(trimmed) || trimmed == "/" {
            return;
        }
        let resolved = fs::canonicalize(trimmed)
            .ok()
            .and_then(|p| p.to_str().map(str::to_owned))
            .filter(|p| is_safe_sbpl_path(p) && p != "/")
            .unwrap_or_else(|| trimmed.to_string());
        if !homes.contains(&resolved) {
            homes.push(resolved);
        }
        if !homes.iter().any(|h| h == trimmed) {
            homes.push(trimmed.to_string());
        }
    };

    for candidate in [std::env::var("HOME").ok(), raw_env.get("HOME").cloned()]
        .into_iter()
        .flatten()
    {
        register(&candidate);
    }

    // Derive `/Users/<username>` from `canonical_wt` so overriding `HOME` cannot un-protect
    // the real macOS user home directory.
    let wt_parts: Vec<&str> = canonical_wt
        .split('/')
        .filter(|seg| !seg.is_empty())
        .collect();
    if wt_parts.len() >= 2 && wt_parts[0] == "Users" && !wt_parts[1].is_empty() {
        register(&format!("/Users/{}", wt_parts[1]));
    }

    homes
}

fn is_disallowed_toolchain_dir(clean: &str, homes: &[String]) -> bool {
    if matches!(
        clean,
        "/" | "/Users"
            | "/home"
            | "/root"
            | "/private"
            | "/var"
            | "/private/var"
            | "/var/folders"
            | "/private/var/folders"
            | "/tmp"
            | "/private/tmp"
            | "/etc"
            | "/private/etc"
    ) {
        return true;
    }

    let cand_path = Path::new(clean);
    for home in homes {
        let home_path = Path::new(home);
        // Reject `$HOME` itself or any ancestor of `$HOME` (e.g. `/Users`).
        if cand_path == home_path || home_path.starts_with(cand_path) {
            return true;
        }
        for rel in DISALLOWED_TOOLCHAIN_HOME_REL_PATHS {
            let forbidden = home_path.join(rel);
            if cand_path == forbidden || cand_path.starts_with(&forbidden) {
                return true;
            }
        }
    }

    clean.contains("/.ssh")
        || clean.contains("/.aws")
        || clean.contains("/.kube")
        || clean.contains("/.gnupg")
        || clean.contains("/.docker")
        || clean.contains("/.forgeway")
        || clean.contains("/Library/Keychains")
}

fn collect_safe_toolchain_read_dirs(
    env: &BTreeMap<String, String>,
    homes: &[String],
) -> (Vec<String>, Vec<String>) {
    let mut candidates = Vec::new();
    let mut cargo_candidates = Vec::new();
    for key in [
        "CARGO_HOME",
        "RUSTUP_HOME",
        "GOPATH",
        "GOROOT",
        "GOCACHE",
        "GOMODCACHE",
        "VIRTUAL_ENV",
    ] {
        if let Some(val) = env.get(key) {
            if key == "GOPATH" {
                for entry in std::env::split_paths(val) {
                    if let Some(s) = entry.to_str() {
                        let trimmed = s.trim();
                        if !trimmed.is_empty() {
                            candidates.push(trimmed.to_string());
                        }
                    }
                }
            } else {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    candidates.push(trimmed.to_string());
                    if key == "CARGO_HOME" {
                        cargo_candidates.push(trimmed.to_string());
                    }
                }
            }
        }
    }
    for home in homes {
        let cargo_dir = format!("{home}/.cargo");
        candidates.push(cargo_dir.clone());
        cargo_candidates.push(cargo_dir);
        candidates.push(format!("{home}/.rustup"));
        candidates.push(format!("{home}/.pyenv"));
        candidates.push(format!("{home}/.nvm"));
        candidates.push(format!("{home}/.bun"));
        candidates.push(format!("{home}/.local"));
    }
    if let Some(path_val) = env.get("PATH") {
        for entry in path_val.split(':') {
            let trimmed = entry.trim();
            if !trimmed.is_empty() {
                candidates.push(trimmed.to_string());
                if let Some(parent) = Path::new(trimmed).parent().and_then(Path::to_str) {
                    let parent_clean = parent.trim_end_matches('/');
                    if !parent_clean.is_empty() && !is_disallowed_toolchain_dir(parent_clean, homes)
                    {
                        candidates.push(parent_clean.to_string());
                    }
                }
            }
        }
    }

    let mut out = Vec::new();
    for cand in candidates {
        if cand.is_empty() {
            continue;
        }
        let Ok(canon) = fs::canonicalize(&cand) else {
            continue;
        };
        let Some(canon_str) = canon.to_str() else {
            continue;
        };
        let clean = canon_str.trim_end_matches('/');
        if !is_safe_sbpl_path(clean) || is_disallowed_toolchain_dir(clean, homes) {
            continue;
        }
        if !out.iter().any(|existing| existing == clean) {
            out.push(clean.to_string());
        }
    }

    let mut cargo_homes = Vec::new();
    for cand in cargo_candidates {
        let resolved = fs::canonicalize(&cand)
            .ok()
            .and_then(|p| p.to_str().map(str::to_owned))
            .unwrap_or(cand);
        let clean = resolved.trim_end_matches('/');
        if is_safe_sbpl_path(clean)
            && !is_disallowed_toolchain_dir(clean, homes)
            && !cargo_homes.iter().any(|existing| existing == clean)
        {
            cargo_homes.push(clean.to_string());
        }
    }

    (out, cargo_homes)
}

pub(crate) fn validate_and_canonicalize_worktree(
    worktree_dir: &Path,
) -> Result<String, AgentError> {
    let display = worktree_dir.display().to_string();
    if display.trim().is_empty() {
        return Err(AgentError::InvalidWorktree {
            path: display,
            reason: "worktree path must not be empty".to_string(),
        });
    }

    let meta = fs::symlink_metadata(worktree_dir).map_err(|e| AgentError::InvalidWorktree {
        path: display.clone(),
        reason: format!("worktree does not exist or cannot be stat'd: {e}"),
    })?;

    if meta.file_type().is_symlink() {
        return Err(AgentError::InvalidWorktree {
            path: display,
            reason: "worktree path must not be a symlink".to_string(),
        });
    }

    if !meta.file_type().is_dir() {
        return Err(AgentError::InvalidWorktree {
            path: display,
            reason: "worktree path is not a directory".to_string(),
        });
    }

    // Also inspect intermediate components so a symlinked parent directory inside a
    // workspace cannot redirect writes outside the intended tree (excluding macOS root
    // OS aliases `/var`, `/tmp`, `/etc` -> `/private/*`).
    let abs_worktree = if worktree_dir.is_absolute() {
        worktree_dir.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| AgentError::InvalidWorktree {
                path: display.clone(),
                reason: format!("failed reading current_dir: {e}"),
            })?
            .join(worktree_dir)
    };

    {
        let mut cursor = PathBuf::new();
        for comp in abs_worktree.components() {
            cursor.push(comp);
            if matches!(comp, Component::RootDir | Component::CurDir) {
                continue;
            }
            if is_macos_system_root_symlink(&cursor) {
                continue;
            }
            let comp_meta =
                fs::symlink_metadata(&cursor).map_err(|e| AgentError::InvalidWorktree {
                    path: display.clone(),
                    reason: format!("failed inspecting ancestor `{}`: {e}", cursor.display()),
                })?;
            if comp_meta.file_type().is_symlink() {
                return Err(AgentError::InvalidWorktree {
                    path: display,
                    reason: format!(
                        "worktree ancestor `{}` must not be a symlink",
                        cursor.display()
                    ),
                });
            }
        }
    }

    let canonical = fs::canonicalize(worktree_dir).map_err(|e| AgentError::InvalidWorktree {
        path: display.clone(),
        reason: format!("failed canonicalizing worktree: {e}"),
    })?;

    let canonical_str = canonical
        .to_str()
        .ok_or_else(|| AgentError::InvalidWorktree {
            path: display.clone(),
            reason: "canonical worktree path is not valid UTF-8".to_string(),
        })?;

    if canonical_str
        .chars()
        .any(|c| matches!(c, '"' | '\\' | '\n' | '\r' | '\0'))
    {
        return Err(AgentError::InvalidWorktree {
            path: display,
            reason: "worktree path contains characters disallowed in sandbox profiles".to_string(),
        });
    }

    if matches!(
        canonical_str,
        "/" | "/usr" | "/bin" | "/sbin" | "/lib" | "/etc" | "/private" | "/private/etc" | "/System"
    ) {
        return Err(AgentError::InvalidWorktree {
            path: display,
            reason: format!("refusing system root `{canonical_str}` as writable sandbox worktree"),
        });
    }

    Ok(canonical_str.to_string())
}

fn is_macos_system_root_symlink(path: &Path) -> bool {
    matches!(path.to_str(), Some("/var") | Some("/tmp") | Some("/etc"))
}

pub(crate) fn render_seatbelt_profile_with_policy(
    canonical_worktree: &str,
    private_tmp: &str,
    extra_read_dirs: &[String],
    cargo_homes: &[String],
    sensitive_homes: &[String],
    policy: SandboxNetworkPolicy,
) -> String {
    let mut read_allow_rules = vec![
        "  (literal \"/\")".to_string(),
        "  (subpath \"/usr\")".to_string(),
        "  (subpath \"/bin\")".to_string(),
        "  (subpath \"/sbin\")".to_string(),
        "  (subpath \"/System\")".to_string(),
        "  (subpath \"/Library/Apple\")".to_string(),
        "  (subpath \"/Library/Preferences\")".to_string(),
        "  (subpath \"/Library/Frameworks\")".to_string(),
        "  (subpath \"/Library/Developer\")".to_string(),
        "  (subpath \"/Applications/Xcode.app\")".to_string(),
        "  (regex #\"^/Applications/Xcode[^/]*\\.app(/.*)?$\")".to_string(),
        "  (subpath \"/opt/homebrew\")".to_string(),
        "  (subpath \"/opt/local\")".to_string(),
        "  (subpath \"/nix\")".to_string(),
        "  (subpath \"/usr/local\")".to_string(),
        "  (subpath \"/dev\")".to_string(),
        "  (subpath \"/private/etc\")".to_string(),
        "  (literal \"/etc\")".to_string(),
        "  (subpath \"/private/var/db/dyld\")".to_string(),
        "  (subpath \"/private/var/db/timezone\")".to_string(),
        "  (subpath \"/private/var/db/mds\")".to_string(),
        "  (subpath \"/private/var/select\")".to_string(),
        format!("  (subpath \"{canonical_worktree}\")"),
        format!("  (subpath \"{private_tmp}\")"),
    ];
    for dir in extra_read_dirs {
        read_allow_rules.push(format!("  (subpath \"{dir}\")"));
    }

    let mut read_deny_rules = Vec::new();
    for home in sensitive_homes {
        for sensitive in SENSITIVE_HOME_REL_PATHS {
            read_deny_rules.push(format!("  (subpath \"{home}/{sensitive}\")"));
        }
        read_deny_rules.push(format!("  (literal \"{home}/.cargo/credentials\")"));
        read_deny_rules.push(format!("  (literal \"{home}/.cargo/credentials.toml\")"));
    }
    for ch in cargo_homes {
        let lit_plain = format!("  (literal \"{ch}/credentials\")");
        let lit_toml = format!("  (literal \"{ch}/credentials.toml\")");
        if !read_deny_rules.contains(&lit_plain) {
            read_deny_rules.push(lit_plain);
        }
        if !read_deny_rules.contains(&lit_toml) {
            read_deny_rules.push(lit_toml);
        }
    }
    read_deny_rules.push(format!(
        "  (literal \"{canonical_worktree}/.forgeway/signing.seed\")"
    ));
    read_deny_rules.push("  (regex #\"^.*/\\.ssh(/.*)?$\")".to_string());
    read_deny_rules.push("  (regex #\"^.*/\\.aws(/.*)?$\")".to_string());
    read_deny_rules.push("  (regex #\"^.*/\\.kube(/.*)?$\")".to_string());
    read_deny_rules.push("  (regex #\"^.*/\\.gnupg(/.*)?$\")".to_string());
    read_deny_rules.push("  (regex #\"^.*/\\.docker(/.*)?$\")".to_string());
    read_deny_rules.push("  (regex #\"^.*/\\.netrc$\")".to_string());
    read_deny_rules.push("  (regex #\"^.*/\\.gitconfig$\")".to_string());
    read_deny_rules.push("  (regex #\"^.*/Library/Keychains(/.*)?$\")".to_string());
    read_deny_rules.push("  (regex #\"^.*/\\.cargo/credentials(\\.toml)?$\")".to_string());
    read_deny_rules.push("  (regex #\"^.*/\\.forgeway/signing\\.seed$\")".to_string());

    let loopback_rules = match policy {
        SandboxNetworkPolicy::DenyAll => String::new(),
        SandboxNetworkPolicy::LoopbackOnly { port } => format!(
            "\n(allow network-bind (local ip \"localhost:{port}\"))\n\
             (allow network-inbound (local ip \"localhost:{port}\"))\n\
             (allow network-outbound (remote ip \"localhost:*\"))"
        ),
    };

    format!(
        "(version 1)\n\
         (deny default)\n\
         (deny network*){loopback_rules}\n\
         (allow process-exec* process-fork)\n\
         (allow signal (target self))\n\
         (allow sysctl-read file-ioctl)\n\
         (allow mach-lookup\n\
           (global-name \"com.apple.system.logger\")\n\
           (global-name \"com.apple.SystemConfiguration.configd\"))\n\
         (allow file-read-metadata)\n\
         (allow file-read*\n\
         {read_allow})\n\
         (deny file-read*\n\
         {read_deny})\n\
         (allow file-write*\n\
           (subpath \"{canonical_worktree}\")\n\
           (subpath \"{private_tmp}\")\n\
           (literal \"/dev/null\")\n\
           (literal \"/dev/zero\")\n\
           (literal \"/dev/dtracehelper\"))\n\
         (deny file-write*\n\
           (literal \"{canonical_worktree}/.git\")\n\
           (subpath \"{canonical_worktree}/.git\")\n\
           (literal \"{canonical_worktree}/.forgeway/signing.seed\"))",
        read_allow = read_allow_rules.join("\n"),
        read_deny = read_deny_rules.join("\n"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seatbelt_profile_blocks_cargo_credentials_sensitive_home_paths_and_toolchain_smuggling() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let fake_home = fs::canonicalize(tmp.path()).expect("canon");
        let fake_home_str = fake_home.to_string_lossy().to_string();
        let fake_cargo = fake_home.join(".cargo");
        let fake_ssh = fake_home.join(".ssh");
        let fake_docker = fake_home.join(".docker");
        fs::create_dir_all(&fake_cargo).unwrap();
        fs::create_dir_all(&fake_ssh).unwrap();
        fs::create_dir_all(&fake_docker).unwrap();

        let mut env = BTreeMap::new();
        env.insert("HOME".to_string(), fake_home_str.clone());
        env.insert(
            "CARGO_HOME".to_string(),
            fake_cargo.to_string_lossy().to_string(),
        );
        // Attempt toolchain env-var smuggling for `/Users`, `$HOME`, `$HOME/.ssh`, `$HOME/.docker`.
        env.insert("GOROOT".to_string(), "/Users".to_string());
        env.insert(
            "RUSTUP_HOME".to_string(),
            fake_ssh.to_string_lossy().to_string(),
        );
        env.insert(
            "VIRTUAL_ENV".to_string(),
            fake_docker.to_string_lossy().to_string(),
        );
        env.insert(
            "GOPATH".to_string(),
            format!("{fake_home_str}:/private/var/folders"),
        );

        let homes = collect_sensitive_home_dirs("/Users/testdev/projects/wt", &env);
        assert!(homes.iter().any(|h| h == "/Users/testdev"));
        assert!(homes.iter().any(|h| h == &fake_home_str));

        let (extra_read_dirs, cargo_homes) = collect_safe_toolchain_read_dirs(&env, &homes);
        assert!(!extra_read_dirs.iter().any(|d| d == "/Users"));
        assert!(!extra_read_dirs.iter().any(|d| d == &fake_home_str));
        assert!(!extra_read_dirs.iter().any(|d| d.ends_with("/.ssh")));
        assert!(!extra_read_dirs.iter().any(|d| d.ends_with("/.docker")));
        assert!(extra_read_dirs.iter().any(|d| d.ends_with("/.cargo")));

        let profile = render_seatbelt_profile_with_policy(
            "/Users/testdev/projects/wt",
            "/private/tmp/fw-sandbox-0123456789abcdef",
            &extra_read_dirs,
            &cargo_homes,
            &homes,
            SandboxNetworkPolicy::DenyAll,
        );
        assert!(!profile.contains("(allow file-read*)"));
        assert!(!profile.contains("(subpath \"/Library\")"));
        assert!(profile.contains("(subpath \"/Library/Developer\")"));
        assert!(profile.contains("(regex #\"^/Applications/Xcode[^/]*\\.app(/.*)?$\")"));
        assert!(profile.contains(&format!("(literal \"{fake_home_str}/.cargo/credentials\")")));
        assert!(profile.contains(&format!(
            "(literal \"{fake_home_str}/.cargo/credentials.toml\")"
        )));
        for denied in [
            ".ssh",
            ".aws",
            ".kube",
            ".gnupg",
            ".docker",
            ".netrc",
            ".gitconfig",
            "Library/Keychains",
        ] {
            assert!(
                profile.contains(&format!("(subpath \"/Users/testdev/{denied}\")")),
                "missing deny for {denied} in:\n{profile}"
            );
        }
    }
}
