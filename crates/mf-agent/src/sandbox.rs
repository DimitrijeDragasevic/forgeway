//! Network-denied OS sandbox command builder (`Seatbelt`, `bubblewrap`, `microVM`)
//! and credential environment scrubber (`product-plan.md §3.3`).

use std::collections::{BTreeMap, BTreeSet};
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
            let profile = render_seatbelt_profile_with_env(Path::new(&canonical_wt), &env);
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
            let mut args = Vec::with_capacity(16 + inner_cmd.len());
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
                canonical_wt,
                "/workspace".to_string(),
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
    env.entry("TMPDIR".to_string())
        .or_insert_with(|| "/private/tmp".to_string());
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

const SENSITIVE_HOME_REL_PATHS: &[&str] = &[
    ".ssh",
    ".aws",
    ".gnupg",
    ".kube",
    ".docker",
    ".netrc",
    ".gitconfig",
    "Library/Keychains",
];

const DISALLOWED_TOOLCHAIN_HOME_REL_PATHS: &[&str] = &[
    ".ssh",
    ".aws",
    ".gnupg",
    ".kube",
    ".docker",
    ".config",
    "Library/Keychains",
];

/// Renders a macOS Seatbelt (`sandbox-exec`) profile restricting `file-read*` strictly to
/// `canonical_worktree`, macOS system paths, and validated compiler toolchain paths while
/// denying access to `$HOME` (`~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.kube`, `~/.docker`,
/// `~/.netrc`, `~/.gitconfig`, `~/Library/Keychains`, and Cargo publish credentials).
pub fn render_seatbelt_profile(canonical_worktree: &Path) -> String {
    render_seatbelt_profile_from_vars(canonical_worktree, &BTreeMap::new(), true)
}

pub(crate) fn render_seatbelt_profile_with_env(
    canonical_worktree: &Path,
    env: &BTreeMap<String, String>,
) -> String {
    render_seatbelt_profile_from_vars(canonical_worktree, env, true)
}

fn render_seatbelt_profile_from_vars(
    canonical_worktree: &Path,
    env: &BTreeMap<String, String>,
    include_host_env: bool,
) -> String {
    let wt_norm = normalize_lexical_abs_path(canonical_worktree)
        .unwrap_or_else(|| canonical_worktree.to_path_buf());
    let wt_escaped = escape_sbpl_path(&wt_norm.to_string_lossy());

    let (primary_home, protected_homes) =
        collect_protected_homes(&wt_norm, env, include_host_env);

    // Resolve dynamic toolchain directories (excluding `/`, `/Users`, `$HOME`, and sensitive `$HOME/*`).
    let mut dynamic_toolchains: Vec<PathBuf> = Vec::new();
    let mut seen_toolchains: BTreeSet<PathBuf> = BTreeSet::new();
    let mut cargo_homes: Vec<PathBuf> = Vec::new();

    for key in [
        "RUSTUP_HOME",
        "CARGO_HOME",
        "GOROOT",
        "GOPATH",
        "VIRTUAL_ENV",
    ] {
        let raw_opt = env
            .get(key)
            .cloned()
            .or_else(|| include_host_env.then(|| std::env::var(key).ok()).flatten());

        let raw_candidates: Vec<PathBuf> = match raw_opt {
            Some(raw) if !raw.trim().is_empty() => {
                if key == "GOPATH" {
                    std::env::split_paths(&raw)
                        .filter(|p| !p.as_os_str().is_empty())
                        .collect()
                } else {
                    vec![PathBuf::from(raw.trim())]
                }
            }
            _ => match (key, primary_home.as_ref()) {
                ("RUSTUP_HOME", Some(home)) => vec![home.join(".rustup")],
                ("CARGO_HOME", Some(home)) => vec![home.join(".cargo")],
                _ => Vec::new(),
            },
        };

        for raw_cand in raw_candidates {
            let Some(resolved) = resolve_existing_or_lexical_dir(&raw_cand) else {
                continue;
            };
            if is_disallowed_toolchain_dir(&resolved, &protected_homes) {
                continue;
            }
            if seen_toolchains.insert(resolved.clone()) {
                dynamic_toolchains.push(resolved.clone());
            }
            if key == "CARGO_HOME" && !cargo_homes.contains(&resolved) {
                cargo_homes.push(resolved);
            }
        }
    }

    // `file-read-metadata` on root literals and strict ancestor literals permits `stat`/`getcwd`/`realpath`
    // traversal without granting `file-read-data` (`readdir`/`ls` or file open) on `$HOME` or `/private/var/folders`.
    let mut metadata_literals: Vec<String> = Vec::new();
    let mut seen_meta: BTreeSet<String> = BTreeSet::new();
    let mut push_meta_literal = |raw: &str| {
        let escaped = escape_sbpl_path(raw);
        if !escaped.is_empty() && seen_meta.insert(escaped.clone()) {
            metadata_literals.push(escaped);
        }
    };

    for root_lit in [
        "/",
        "/etc",
        "/tmp",
        "/var",
        "/private",
        "/private/var",
        "/opt",
        "/Library",
        "/Applications",
        "/Users",
    ] {
        push_meta_literal(root_lit);
    }

    for anc in wt_norm.ancestors().skip(1) {
        if let Some(s) = anc.to_str() {
            push_meta_literal(s);
        }
    }
    for tc in &dynamic_toolchains {
        for anc in tc.ancestors().skip(1) {
            if let Some(s) = anc.to_str() {
                push_meta_literal(s);
            }
        }
    }

    let mut out = String::with_capacity(2048);
    out.push_str(
        "(version 1)\n\
         (deny default)\n\
         (deny network*)\n\
         (allow process-exec* process-fork)\n\
         (allow signal (target self))\n\
         (allow sysctl-read mach-lookup file-ioctl)\n\
         (allow file-read-metadata",
    );
    for lit in &metadata_literals {
        out.push_str(&format!("\n  (literal \"{lit}\")"));
    }
    out.push_str(")\n");

    // `file-read*` strictly scoped to the worktree, system paths, and validated toolchain paths.
    out.push_str(&format!(
        "(allow file-read*\n\
           (subpath \"{wt_escaped}\")\n\
           (subpath \"/System\")\n\
           (subpath \"/usr\")\n\
           (subpath \"/bin\")\n\
           (subpath \"/sbin\")\n\
           (subpath \"/dev\")\n\
           (subpath \"/private/tmp\")\n\
           (subpath \"/private/etc\")\n\
           (subpath \"/private/var/select\")\n\
           (subpath \"/private/var/db/timezone\")\n\
           (subpath \"/private/var/db/mds\")\n\
           (subpath \"/Library/Apple\")\n\
           (subpath \"/Library/Preferences\")\n\
           (subpath \"/Library/Frameworks\")\n\
           (subpath \"/Library/Developer\")\n\
           (literal \"/etc\")\n\
           (literal \"/tmp\")\n\
           (literal \"/var\")\n\
           (subpath \"/Applications/Xcode.app\")\n\
           (subpath \"/opt/homebrew\")\n\
           (subpath \"/opt/local\")\n\
           (subpath \"/nix\")"
    ));

    let cargo_set: BTreeSet<&Path> = cargo_homes.iter().map(PathBuf::as_path).collect();
    for tc in &dynamic_toolchains {
        if cargo_set.contains(tc.as_path()) {
            continue;
        }
        let tc_esc = escape_sbpl_path(&tc.to_string_lossy());
        out.push_str(&format!("\n  (subpath \"{tc_esc}\")"));
    }
    out.push_str(")\n");

    // Emit each `CARGO_HOME` read rule immediately followed by a credential file deny rule.
    for ch in &cargo_homes {
        let ch_esc = escape_sbpl_path(&ch.to_string_lossy());
        out.push_str(&format!(
            "(allow file-read*\n  (subpath \"{ch_esc}\"))\n\
             (deny file-read*\n  (literal \"{ch_esc}/credentials\")\n  (literal \"{ch_esc}/credentials.toml\"))\n"
        ));
    }

    // Explicit trailing `file-read*` deny rules for sensitive `$HOME` credential paths.
    let mut sensitive_denies: Vec<String> = Vec::new();
    let mut seen_denies: BTreeSet<String> = BTreeSet::new();
    for home in &protected_homes {
        for rel in SENSITIVE_HOME_REL_PATHS {
            let sens = home.join(rel);
            if wt_norm.starts_with(&sens) {
                continue;
            }
            let esc = escape_sbpl_path(&sens.to_string_lossy());
            if !esc.is_empty() && seen_denies.insert(esc.clone()) {
                sensitive_denies.push(esc);
            }
        }
    }
    if !sensitive_denies.is_empty() {
        out.push_str("(deny file-read*");
        for sens_esc in &sensitive_denies {
            out.push_str(&format!("\n  (subpath \"{sens_esc}\")"));
        }
        out.push_str(")\n");
    }

    out.push_str(&format!(
        "(allow file-write*\n\
           (subpath \"{wt_escaped}\")\n\
           (subpath \"/private/tmp\")\n\
           (literal \"/dev/null\")\n\
           (literal \"/dev/zero\")\n\
           (literal \"/dev/dtracehelper\"))"
    ));

    out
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

fn normalize_lexical_abs_path(path: &Path) -> Option<PathBuf> {
    let raw = path.to_str()?;
    if raw.is_empty() || raw.chars().any(|c| matches!(c, '\0' | '\n' | '\r')) || !path.is_absolute()
    {
        return None;
    }

    let mut normalized = PathBuf::from("/");
    for comp in path.components() {
        match comp {
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                let _ = normalized.pop();
            }
            Component::Normal(seg) => {
                normalized.push(seg);
            }
            Component::Prefix(_) => return None,
        }
    }
    Some(normalized)
}

fn resolve_existing_or_lexical_dir(candidate: &Path) -> Option<PathBuf> {
    let lexical = normalize_lexical_abs_path(candidate)?;
    match fs::symlink_metadata(candidate) {
        Ok(_) => {
            let canon = fs::canonicalize(candidate).ok()?;
            if !canon.is_dir() {
                return None;
            }
            normalize_lexical_abs_path(&canon)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(lexical),
        Err(_) => None,
    }
}

fn collect_protected_homes(
    wt_norm: &Path,
    env: &BTreeMap<String, String>,
    include_host_env: bool,
) -> (Option<PathBuf>, Vec<PathBuf>) {
    let mut primary_home: Option<PathBuf> = None;
    let mut homes: Vec<PathBuf> = Vec::new();
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();

    let mut register_home = |raw_path: &Path, set_primary: bool| {
        if let Some(lex) = normalize_lexical_abs_path(raw_path) {
            if lex != Path::new("/") && lex != Path::new("/Users") {
                if set_primary && primary_home.is_none() {
                    primary_home = Some(lex.clone());
                }
                if seen.insert(lex.clone()) {
                    homes.push(lex);
                }
            }
        }
        if let Ok(canon) = fs::canonicalize(raw_path) {
            if let Some(canon_norm) = normalize_lexical_abs_path(&canon) {
                if canon_norm != Path::new("/") && canon_norm != Path::new("/Users") {
                    if set_primary && primary_home.is_none() {
                        primary_home = Some(canon_norm.clone());
                    }
                    if seen.insert(canon_norm.clone()) {
                        homes.push(canon_norm);
                    }
                }
            }
        }
    };

    if let Some(env_home) = env.get("HOME") {
        let trimmed = env_home.trim();
        if !trimmed.is_empty() {
            register_home(Path::new(trimmed), true);
        }
    }
    if include_host_env {
        if let Ok(host_home) = std::env::var("HOME") {
            let trimmed = host_home.trim();
            if !trimmed.is_empty() {
                register_home(Path::new(trimmed), true);
            }
        }
    }

    // Also extract `/Users/<username>` if `canonical_worktree` resides under `/Users/<username>/...`.
    let mut comps = wt_norm.components();
    if matches!(comps.next(), Some(Component::RootDir)) {
        if let (Some(Component::Normal(users_seg)), Some(Component::Normal(username))) =
            (comps.next(), comps.next())
        {
            if users_seg == "Users" && !username.is_empty() {
                let derived = PathBuf::from("/Users").join(username);
                register_home(&derived, true);
            }
        }
    }

    (primary_home, homes)
}

fn is_disallowed_toolchain_dir(candidate: &Path, homes: &[PathBuf]) -> bool {
    if matches!(
        candidate.to_str(),
        Some(
            "/" | "/Users"
                | "/private"
                | "/var"
                | "/private/var"
                | "/var/folders"
                | "/private/var/folders"
                | "/tmp"
                | "/private/tmp"
                | "/etc"
                | "/private/etc"
        )
    ) {
        return true;
    }

    for home in homes {
        // Reject `$HOME` itself or any ancestor of `$HOME`.
        if candidate == home || home.starts_with(candidate) {
            return true;
        }
        for rel in DISALLOWED_TOOLCHAIN_HOME_REL_PATHS {
            let forbidden = home.join(rel);
            if candidate == forbidden || candidate.starts_with(&forbidden) {
                return true;
            }
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seatbelt_profile_removes_unrestricted_file_read_and_protects_home_and_cargo_credentials() {
        let mut env = BTreeMap::new();
        env.insert("HOME".to_string(), "/Users/testdev".to_string());
        env.insert(
            "CARGO_HOME".to_string(),
            "/Users/testdev/.cargo".to_string(),
        );
        env.insert(
            "RUSTUP_HOME".to_string(),
            "/Users/testdev/.rustup".to_string(),
        );

        let wt = Path::new("/Users/testdev/projects/makefast-wt");
        let profile = render_seatbelt_profile_from_vars(wt, &env, false);

        // Global `(allow file-read*)` must NEVER appear.
        assert!(
            !profile.contains("(allow file-read*)"),
            "global `(allow file-read*)` must not be present:\n{profile}"
        );
        assert!(
            !profile.contains("/private/var/folders\")\n"),
            "must not allow global `/private/var/folders` subpath"
        );

        // Worktree, system, and toolchain subpaths are allowed; ancestor metadata is literal-only.
        assert!(profile.contains("(subpath \"/Users/testdev/projects/makefast-wt\")"));
        assert!(profile.contains("(literal \"/Users/testdev\")"));
        assert!(!profile.contains("(subpath \"/Users/testdev\")"));
        assert!(profile.contains("(subpath \"/Users/testdev/.cargo\")"));
        assert!(profile.contains("(subpath \"/Users/testdev/.rustup\")"));
        assert!(profile.contains("(literal \"/Users/testdev/.cargo/credentials\")"));
        assert!(profile.contains("(literal \"/Users/testdev/.cargo/credentials.toml\")"));

        for denied in [
            "/Users/testdev/.ssh",
            "/Users/testdev/.aws",
            "/Users/testdev/.gnupg",
            "/Users/testdev/.kube",
            "/Users/testdev/.docker",
            "/Users/testdev/.netrc",
            "/Users/testdev/.gitconfig",
            "/Users/testdev/Library/Keychains",
        ] {
            assert!(
                profile.contains(&format!("(subpath \"{denied}\")")),
                "missing explicit deny for `{denied}` in:\n{profile}"
            );
        }

        // Smuggling `$HOME`, `/Users`, `/`, or `$HOME/.ssh` via toolchain env vars must be rejected.
        let mut poisoned = BTreeMap::new();
        poisoned.insert("HOME".to_string(), "/Users/testdev".to_string());
        poisoned.insert("CARGO_HOME".to_string(), "/Users/testdev".to_string());
        poisoned.insert("RUSTUP_HOME".to_string(), "/Users/testdev/.ssh".to_string());
        poisoned.insert("GOROOT".to_string(), "/Users".to_string());
        poisoned.insert("VIRTUAL_ENV".to_string(), "/Users/testdev/.aws".to_string());
        let poisoned_profile = render_seatbelt_profile_from_vars(
            Path::new("/private/tmp/isolated-wt"),
            &poisoned,
            false,
        );
        assert!(!poisoned_profile.contains("(subpath \"/Users/testdev\")"));
        assert!(!poisoned_profile.contains("(subpath \"/Users\")"));
        assert!(!poisoned_profile.contains("(allow file-read*\n  (subpath \"/Users/testdev/.ssh\")"));

        // `normalize_seatbelt_temp_env` always sets `TMPDIR=/private/tmp` when missing or outside allowed dirs.
        let mut clean_env = BTreeMap::new();
        normalize_seatbelt_temp_env(&mut clean_env, "/private/tmp/isolated-wt");
        assert_eq!(
            clean_env.get("TMPDIR").map(String::as_str),
            Some("/private/tmp")
        );
    }
}
