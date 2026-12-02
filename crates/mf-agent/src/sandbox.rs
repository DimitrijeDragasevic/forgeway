//! Network-denied OS sandbox command builder (`Seatbelt`, `bubblewrap`, `microVM`)
//! and credential environment scrubber (`product-plan.md §3.3`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use mf_fork::ShadowMasker;
use mf_protocol::AgentSandboxBackend;
use serde::{Deserialize, Serialize};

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
    "MAKEFAST_FORK_ID",
    "MAKEFAST_SANDBOX",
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

/// Prepared OS-level sandbox command plan with network egress strictly disabled
/// and all host/cloud/LLM credentials scrubbed from `env`.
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
    let value_masker = ShadowMasker::new("mf-agent-env-value-guard");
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

    let canonical_wt = validate_and_canonicalize_worktree(worktree_dir)?;
    let mut env = scrub_environment_for_agent(raw_env);

    match backend {
        AgentSandboxBackend::MacosSeatbelt => {
            normalize_seatbelt_temp_env(&mut env, &canonical_wt);
            let profile = render_seatbelt_profile(&canonical_wt);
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
                network_denied: true,
            })
        }
        AgentSandboxBackend::LinuxBubblewrap => {
            let dot_git = Path::new(&canonical_wt).join(".git");
            let has_dot_git = fs::symlink_metadata(&dot_git).is_ok();
            let mut args = Vec::with_capacity(20 + inner_cmd.len());
            args.extend([
                "--unshare-all".to_string(),
                "--die-with-parent".to_string(),
                "--ro-bind".to_string(),
                "/usr".to_string(),
                "/usr".to_string(),
                "--ro-bind".to_string(),
                "/bin".to_string(),
                "/bin".to_string(),
                "--bind".to_string(),
                canonical_wt.clone(),
                "/workspace".to_string(),
            ]);
            if has_dot_git {
                args.extend([
                    "--ro-bind".to_string(),
                    format!("{canonical_wt}/.git"),
                    "/workspace/.git".to_string(),
                ]);
            }
            args.extend([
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
                network_denied: true,
            })
        }
        AgentSandboxBackend::MicroVm => {
            let mut args = Vec::with_capacity(5 + inner_cmd.len());
            args.push("--net=none".to_string());
            args.push("--rootfs-readonly".to_string());
            args.push(format!("--workspace={canonical_wt}"));
            args.push("--workdir=/workspace".to_string());
            args.push("--".to_string());
            args.extend(inner_cmd.iter().cloned());

            Ok(SandboxCommandPlan {
                backend,
                program: "mf-microvm-run".to_string(),
                args,
                env,
                seatbelt_profile: None,
                network_denied: true,
            })
        }
    }
}

fn is_allowed_env_key(key: &str) -> bool {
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

pub(crate) fn normalize_seatbelt_temp_env(env: &mut BTreeMap<String, String>, canonical_wt: &str) {
    for temp_key in ["TMPDIR", "TMP", "TEMP"] {
        if let Some(val) = env.get_mut(temp_key) {
            let trimmed = val.trim_end_matches('/');
            let allowed = trimmed == "/private/tmp"
                || trimmed.starts_with("/private/tmp/")
                || trimmed == "/tmp"
                || trimmed.starts_with("/tmp/")
                || trimmed == canonical_wt
                || trimmed.starts_with(&format!("{canonical_wt}/"));
            if !allowed {
                *val = "/private/tmp".to_string();
            }
        }
    }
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

fn escape_sbpl_path(raw: &str) -> String {
    let trimmed = if raw.len() > 1 {
        raw.trim_end_matches('/')
    } else {
        raw
    };
    let mut escaped = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            _ => escaped.push(ch),
        }
    }
    escaped
}

pub(crate) fn render_seatbelt_profile(canonical_worktree: &str) -> String {
    let wt = escape_sbpl_path(canonical_worktree);
    format!(
        "(version 1)\n\
         (deny default)\n\
         (deny network*)\n\
         (allow process-exec* process-fork)\n\
         (allow signal (target self))\n\
         (allow sysctl-read mach-lookup file-ioctl)\n\
         (allow file-read*)\n\
         (allow file-write*\n\
           (subpath \"{wt}\")\n\
           (subpath \"/private/tmp\")\n\
           (literal \"/dev/null\")\n\
           (literal \"/dev/zero\")\n\
           (literal \"/dev/dtracehelper\"))\n\
         (deny file-write*\n\
           (literal \"{wt}/.git\")\n\
           (subpath \"{wt}/.git\"))"
    )
}
