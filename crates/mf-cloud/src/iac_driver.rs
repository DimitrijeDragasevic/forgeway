//! OpenTofu and customer-Terraform CLI driver (`product-plan.md §3.2`) plus the
//! `.terraform.lock.hcl` parser and `zh:` SHA-256 / gzip-bomb / tar-traversal provider
//! archive verifier.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use mf_protocol::sha256_hex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::sync::watch;

use crate::plan_reader::hide_plan_secrets;
use crate::CloudError;

/// Maximum permitted decompressed size for a provider archive (`128 MiB`), blocking
/// zip/gzip decompression bombs before any filesystem writes occur.
pub const MAX_PROVIDER_ARCHIVE_DECOMPRESSED_BYTES: u64 = 128 * 1024 * 1024;

/// Maximum number of entries permitted in a provider tar archive.
pub const MAX_PROVIDER_ARCHIVE_ENTRIES: usize = 4_096;

/// Maximum permitted stdout or stderr bytes captured from a single engine command (`64 MiB`).
pub const MAX_ENGINE_OUTPUT_BYTES: usize = 64 * 1024 * 1024;

/// How long one engine command may run before it is stopped (`init` downloading providers
/// and `plan` refreshing a large state can both take minutes).
pub const DEFAULT_ENGINE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const DEFAULT_SAFE_PATH: &str = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";

static ARCHIVE_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// True for the environment variables the engine never receives: those that change how
/// the dynamic loader starts it (`LD_*`, `DYLD_*`), add arguments or redirect CLI/plugin
/// config (`TF_CLI_ARGS`, `TF_CLI_ARGS_<command>`, `TF_CLI_CONFIG_FILE`, `TF_DATA_DIR`,
/// `TF_PLUGIN_CACHE_DIR`, `TF_LOG_PATH`), hijack git/shell execution (`GIT_SSH_COMMAND`,
/// `GIT_EXEC_PATH`, `GIT_CONFIG_PARAMETERS`, `GIT_CONFIG_COUNT`, `BASH_ENV`, `ENV`, `IFS`).
/// Matched without regard to case.
pub fn is_blocked_engine_env(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.starts_with("LD_")
        || upper.starts_with("DYLD_")
        || upper == "TF_CLI_ARGS"
        || upper.starts_with("TF_CLI_ARGS_")
        || matches!(
            upper.as_str(),
            "TF_CLI_CONFIG_FILE"
                | "TF_DATA_DIR"
                | "TF_PLUGIN_CACHE_DIR"
                | "TF_LOG_PATH"
                | "GIT_SSH_COMMAND"
                | "GIT_EXEC_PATH"
                | "GIT_CONFIG_PARAMETERS"
                | "GIT_CONFIG_COUNT"
                | "BASH_ENV"
                | "ENV"
                | "IFS"
        )
}

/// The environment the engine runs with: the user's own (so every credential, proxy and
/// plugin setting the engine and its providers read is there) minus the variables
/// [`is_blocked_engine_env`] names, plus `overrides`, filtered the same way, and the
/// variables that keep the engine non-interactive.
fn engine_environment(
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
    overrides: &BTreeMap<String, String>,
) -> BTreeMap<OsString, OsString> {
    let mut env: BTreeMap<OsString, OsString> = inherited
        .into_iter()
        .filter(|(name, _)| !is_blocked_engine_env(&name.to_string_lossy()))
        .collect();
    if !env.contains_key(OsStr::new("PATH")) {
        env.insert("PATH".into(), DEFAULT_SAFE_PATH.into());
    }
    for (name, value) in overrides {
        let name = name.trim();
        if name.is_empty()
            || name.contains('=')
            || name.contains('\0')
            || value.contains('\0')
            || is_blocked_engine_env(name)
        {
            continue;
        }
        env.insert(name.into(), value.into());
    }
    env.insert("TF_IN_AUTOMATION".into(), "1".into());
    env.insert("CHECKPOINT_DISABLE".into(), "1".into());
    env
}

/// Parses an engine timeout such as `90s`, `30m` or `2h`. The unit is required, so a bare
/// number cannot be misread, and zero is refused.
pub fn parse_engine_timeout(raw: &str) -> Result<Duration, CloudError> {
    let invalid = |reason: &str| CloudError::InvalidInput {
        field: "timeout",
        reason: format!("`{raw}`: {reason}"),
    };
    let trimmed = raw.trim();
    let split = trimmed
        .find(|c: char| !c.is_ascii_digit())
        .ok_or_else(|| invalid("add a unit: s, m or h (for example 30m)"))?;
    let (number, unit) = trimmed.split_at(split);
    let number: u64 = number
        .parse()
        .map_err(|_| invalid("expected a whole number followed by s, m or h"))?;
    let seconds = match unit {
        "s" => Some(number),
        "m" => number.checked_mul(60),
        "h" => number.checked_mul(3600),
        _ => return Err(invalid("the unit must be s, m or h")),
    }
    .ok_or_else(|| invalid("too long"))?;
    if seconds == 0 {
        return Err(invalid("must be more than zero"));
    }
    Ok(Duration::from_secs(seconds))
}

/// Writes a duration the way [`parse_engine_timeout`] reads it (`30m`, `90s`), or in
/// milliseconds when it is not a whole number of seconds.
pub fn format_engine_timeout(timeout: Duration) -> String {
    let secs = timeout.as_secs();
    if secs == 0 || timeout.subsec_nanos() != 0 {
        format!("{}ms", timeout.as_millis())
    } else if secs.is_multiple_of(3600) {
        format!("{}h", secs / 3600)
    } else if secs.is_multiple_of(60) {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

/// A root module directory confined to a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleDir {
    /// Canonical path, with symlinks resolved; the engine runs here.
    pub path: PathBuf,
    /// Path relative to the repository root with `/` separators, `.` for the root itself.
    pub relative: String,
}

/// Resolves `dir` (relative to `repo_root`, or absolute) and requires it to be a directory
/// inside the repository once symlinks and `..` are resolved, so a plan never runs an
/// engine against configuration outside the repository it was asked about.
pub fn resolve_module_dir(repo_root: &Path, dir: &Path) -> Result<ModuleDir, CloudError> {
    let unsafe_path = |reason: String| CloudError::UnsafePath {
        path: dir.display().to_string(),
        reason,
    };
    let root = fs::canonicalize(repo_root).map_err(|e| CloudError::UnsafePath {
        path: repo_root.display().to_string(),
        reason: format!("cannot read the repository root: {e}"),
    })?;
    let joined = repo_root.join(dir);
    fs::metadata(&joined).map_err(|e| unsafe_path(format!("cannot read the directory: {e}")))?;
    let path = fs::canonicalize(joined)
        .map_err(|e| unsafe_path(format!("cannot read the directory: {e}")))?;
    let relative = path.strip_prefix(&root).map_err(|_| {
        unsafe_path(format!(
            "it resolves to `{}`, outside the repository `{}`",
            path.display(),
            root.display()
        ))
    })?;
    if !path.is_dir() {
        return Err(unsafe_path("it is not a directory".to_string()));
    }
    let relative = if relative.as_os_str().is_empty() {
        ".".to_string()
    } else {
        relative
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/")
    };
    Ok(ModuleDir { path, relative })
}

/// Name of the dependency lock file `init` reads, or creates when it is missing.
const LOCK_FILE: &str = ".terraform.lock.hcl";

/// Stops an engine command's whole process group (the engine, its provider plugins, the
/// programs an `external` data source runs) unless disarmed after the command exits: on a
/// timeout, and when the run is abandoned because its future is dropped, as on Ctrl-C.
struct ProcessGroupKiller {
    group: Option<u32>,
}

/// How long a stopped engine may take to exit before its plan directory is removed anyway.
const REAP_STOPPED_ENGINE_WITHIN: Duration = Duration::from_secs(2);

impl ProcessGroupKiller {
    fn new(group: Option<u32>) -> Self {
        Self { group }
    }

    fn disarm(mut self) {
        self.group = None;
    }

    fn kill(&self) {
        #[cfg(unix)]
        if let Some(group) = self.group.and_then(|g| libc::pid_t::try_from(g).ok()) {
            // SAFETY: killpg only sends a signal; the group is the one the engine was
            // started in, which still exists while any process in it runs.
            unsafe {
                libc::killpg(group, libc::SIGKILL);
            }
        }
    }

    /// Kills the group, then waits (briefly) until the engine has exited and been reaped,
    /// so nothing it was writing lands in the plan directory after that is removed.
    async fn stop(self, engine: &mut Child) {
        self.kill();
        let _ = engine.start_kill();
        let _ = tokio::time::timeout(REAP_STOPPED_ENGINE_WITHIN, engine.wait()).await;
        self.disarm();
    }
}

impl Drop for ProcessGroupKiller {
    fn drop(&mut self) {
        self.kill();
    }
}

/// What became of the plan file when a run was stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoppedPlanFile {
    /// Stopped before `plan`, so there was none.
    NotMade,
    Deleted,
    /// Removing it failed; this is where it is.
    Left(PathBuf),
}

/// A `-backend-config` value. As the engine reads its flag, a value containing `=` is a
/// `key=value` setting and anything else is a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendConfig {
    Setting(String),
    File(PathBuf),
}

impl BackendConfig {
    /// Reads `value` as the engine would; a file is taken relative to `base`.
    pub fn parse(value: &str, base: &Path) -> Self {
        if value.contains('=') {
            Self::Setting(value.to_string())
        } else {
            Self::File(base.join(value))
        }
    }
}

/// `path` relative to `base`; both absolute and free of symlinks and `..`.
fn relative_path(path: &Path, base: &Path) -> PathBuf {
    let path: Vec<_> = path.components().collect();
    let base: Vec<_> = base.components().collect();
    let common = path.iter().zip(&base).take_while(|(a, b)| a == b).count();
    let mut out = PathBuf::new();
    for _ in common..base.len() {
        out.push("..");
    }
    for part in &path[common..] {
        out.push(part);
    }
    out
}

/// An engine command line for messages, with each `-backend-config` value hidden: backend
/// settings are often credentials (`password=`, `access_key=`, `sas_token=`).
fn shown_command(binary: &str, args: &[&str]) -> String {
    let shown: Vec<&str> = args
        .iter()
        .map(|a| match a.starts_with("-backend-config=") {
            true => "-backend-config=(hidden)",
            false => a,
        })
        .collect();
    format!("{binary} {}", shown.join(" "))
}

/// Resolves when `stop` is set; never when there is none or its sender is gone.
async fn stop_requested(stop: Option<watch::Receiver<bool>>) {
    if let Some(mut stop) = stop {
        if stop.wait_for(|stopped| *stopped).await.is_ok() {
            return;
        }
    }
    std::future::pending::<()>().await
}

/// Creates an empty file only the current user can read, for the engine to write the plan
/// into: the engine truncates an existing file and keeps its mode.
fn create_private_file(path: &Path) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map(drop)
}

/// A temporary directory only the current user can open, for the binary plan file: the
/// plan holds every attribute value, sensitive ones included.
fn private_temp_dir() -> std::io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("makefast-plan-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir()
}

pub use mf_protocol::IacEngineKind;

/// Finds the binary for `engine`. The other engine is never substituted: a customer who
/// chose Terraform gets a Terraform plan or a clear error, never an OpenTofu plan.
///
/// - `explicit_path` (from `[iac].binary` or `--iac-binary`) must be an executable file. A
///   relative path is taken from the current directory and returned absolute, because the
///   engine runs in the module directory, where a relative path would mean something else.
/// - Otherwise each `PATH` entry is searched for `tofu` or `terraform`.
pub fn locate_engine_binary(
    engine: IacEngineKind,
    explicit_path: Option<&Path>,
) -> Result<PathBuf, CloudError> {
    if let Some(path) = explicit_path {
        if is_executable_regular_file(path) {
            return Ok(std::path::absolute(path)?);
        }
        return Err(CloudError::IacBinaryNotFound {
            reason: format!(
                "the {engine} binary `{}` does not exist or is not executable",
                path.display()
            ),
        });
    }

    let bin_name = if cfg!(windows) {
        format!("{}.exe", engine.binary_name())
    } else {
        engine.binary_name().to_string()
    };
    let search_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|raw| std::env::split_paths(&raw).collect())
        .unwrap_or_default();
    for dir in &search_dirs {
        let candidate = dir.join(&bin_name);
        if is_executable_regular_file(&candidate) {
            return Ok(candidate);
        }
    }

    Err(CloudError::IacBinaryNotFound {
        reason: format!(
            "{engine} was chosen but `{bin_name}` was not found on PATH. Install {engine}, \
             or set `binary` under [iac] in makefast.toml to its path"
        ),
    })
}

/// Reads the engine and version from the first line of `<bin> version`
/// (`OpenTofu v1.13.11`, `Terraform v1.17.2`).
pub fn parse_engine_version(stdout: &str) -> Option<(IacEngineKind, String)> {
    let first = stdout.lines().next()?.trim();
    let (engine, rest) = if let Some(rest) = first.strip_prefix("OpenTofu v") {
        (IacEngineKind::OpenTofu, rest)
    } else if let Some(rest) = first.strip_prefix("Terraform v") {
        (IacEngineKind::Terraform, rest)
    } else {
        return None;
    };
    let version = rest.split_whitespace().next()?.to_string();
    Some((engine, version))
}

/// A `show -json` plan produced by a real engine run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IacPlanOutput {
    pub engine: IacEngineKind,
    pub engine_version: String,
    pub plan_json: String,
}

/// Runs `tofu` or `terraform` in one root module with the user's environment (less the
/// variables [`is_blocked_engine_env`] names) and a per-command timeout.
#[derive(Debug, Clone)]
pub struct IacWorkspaceDriver {
    engine: IacEngineKind,
    binary_path: PathBuf,
    working_dir: PathBuf,
    timeout: Duration,
    extra_env: BTreeMap<String, String>,
    var_files: Vec<PathBuf>,
    backend_config: Vec<String>,
    stop: Option<watch::Receiver<bool>>,
}

impl IacWorkspaceDriver {
    /// Creates a driver after checking `working_dir` is a real non-symlink directory and
    /// `binary_path` is an executable file. A relative `binary_path` is made absolute
    /// against the current directory.
    pub fn new(
        engine: IacEngineKind,
        binary_path: impl Into<PathBuf>,
        working_dir: impl Into<PathBuf>,
    ) -> Result<Self, CloudError> {
        let binary_path = binary_path.into();
        let working_dir = working_dir.into();

        if !is_executable_regular_file(&binary_path) {
            return Err(CloudError::IacBinaryNotFound {
                reason: format!(
                    "the {engine} binary `{}` does not exist or is not executable",
                    binary_path.display()
                ),
            });
        }
        verify_safe_working_dir(&working_dir)?;

        Ok(Self {
            engine,
            binary_path: std::path::absolute(&binary_path)?,
            working_dir,
            timeout: DEFAULT_ENGINE_TIMEOUT,
            extra_env: BTreeMap::new(),
            var_files: Vec::new(),
            backend_config: Vec::new(),
            stop: None,
        })
    }

    /// Locates the binary for `engine` with [`locate_engine_binary`] and binds it to `working_dir`.
    pub fn locate(
        working_dir: impl Into<PathBuf>,
        engine: IacEngineKind,
        explicit_binary: Option<&Path>,
    ) -> Result<Self, CloudError> {
        let binary_path = locate_engine_binary(engine, explicit_binary)?;
        Self::new(engine, binary_path, working_dir)
    }

    /// Overrides the per-command wall-clock timeout ([`DEFAULT_ENGINE_TIMEOUT`] by default).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets an environment variable for the engine, over the inherited one. Names that
    /// [`is_blocked_engine_env`] refuses are dropped here too.
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.extra_env.insert(key.into(), value.into());
        self
    }

    /// Adds a `-var-file` to `plan`, after any added before it (later files win, as with the
    /// engine's own flag). A relative path is made absolute against the current directory.
    pub fn with_var_file(mut self, path: impl AsRef<Path>) -> Result<Self, CloudError> {
        self.var_files.push(std::path::absolute(path.as_ref())?);
        Ok(self)
    }

    /// Adds a `-backend-config` to `init`, after any added before it. A setting is passed as
    /// it is. A file (relative to the current directory) must exist and is passed relative
    /// to the module directory, where the engine runs, so that an `=` elsewhere in its
    /// absolute path cannot make the engine read it as a setting; a file whose path from the
    /// module directory still contains `=` is refused.
    pub fn with_backend_config(mut self, config: BackendConfig) -> Result<Self, CloudError> {
        let value = match config {
            BackendConfig::Setting(setting) => setting,
            BackendConfig::File(path) => {
                if !path.is_file() {
                    return Err(CloudError::IacBackendConfig(format!(
                        "backend config file `{}` is not a file",
                        path.display()
                    )));
                }
                let relative = relative_path(
                    &fs::canonicalize(&path)?,
                    &fs::canonicalize(&self.working_dir)?,
                )
                .display()
                .to_string();
                if relative.contains('=') {
                    return Err(CloudError::IacBackendConfig(format!(
                        "backend config file `{}` cannot be passed to the engine: its path from \
                         the module directory, `{relative}`, contains `=`, so the engine would \
                         read it as a key=value setting. Move or rename it",
                        path.display()
                    )));
                }
                relative
            }
        };
        self.backend_config.push(value);
        Ok(self)
    }

    /// Stops the run when `stop` becomes true: the command running then is stopped with
    /// everything it started, and [`Self::plan_json`] returns [`CloudError::IacStopped`]
    /// once the engine has exited and the plan file is deleted.
    pub fn with_stop(mut self, stop: watch::Receiver<bool>) -> Self {
        self.stop = Some(stop);
        self
    }

    /// True when the module has a `.terraform.lock.hcl`. `init` then only reads it
    /// (`-lockfile=readonly`); without one, `init` creates it when the module uses a
    /// provider that is not built in.
    pub fn has_lock_file(&self) -> bool {
        self.working_dir.join(LOCK_FILE).is_file()
    }

    pub fn engine(&self) -> IacEngineKind {
        self.engine
    }

    pub fn binary_path(&self) -> &Path {
        &self.binary_path
    }

    pub fn working_dir(&self) -> &Path {
        &self.working_dir
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Runs `<bin> version` and checks the binary is the chosen engine. Returns its version.
    pub async fn verify_engine(&self) -> Result<String, CloudError> {
        let (_, stdout, _) = self.run_raw_command(&["version"]).await?;
        match parse_engine_version(&stdout) {
            Some((found, version)) if found == self.engine => Ok(version),
            Some((found, _)) => Err(CloudError::IacBinaryMismatch {
                path: self.binary_path.display().to_string(),
                expected: self.engine.to_string(),
                found: found.to_string(),
            }),
            None => Err(CloudError::IacBinaryMismatch {
                path: self.binary_path.display().to_string(),
                expected: self.engine.to_string(),
                found: "an unrecognised program".to_string(),
            }),
        }
    }

    /// Produces the engine's JSON plan without changing any infrastructure:
    /// `version` (identity check), `init -input=false [-lockfile=readonly]
    /// [-backend-config=…]`, `plan -lock=false [-var-file=…] -out=<private temp file>`, then
    /// `show -json`. `init` uses the configured backend, so the plan is made against the
    /// real state; it writes `.terraform/` in the module directory, and `.terraform.lock.hcl`
    /// when there is none. The binary plan file is created with mode `0600` in a directory
    /// only the current user can open, never in the customer's directory, and is deleted when
    /// this returns or its future is dropped.
    pub async fn plan_json(&self) -> Result<IacPlanOutput, CloudError> {
        let plan_dir = private_temp_dir()?;
        match self
            .plan_json_in(&plan_dir.path().join("plan.tfplan"))
            .await
        {
            Err(CloudError::IacStopped { command, plan_file }) => {
                let plan_file = match plan_file {
                    StoppedPlanFile::NotMade => StoppedPlanFile::NotMade,
                    _ => {
                        let path = plan_dir.path().to_path_buf();
                        match plan_dir.close() {
                            Ok(()) => StoppedPlanFile::Deleted,
                            Err(_) => StoppedPlanFile::Left(path),
                        }
                    }
                };
                Err(CloudError::IacStopped { command, plan_file })
            }
            other => other,
        }
    }

    async fn plan_json_in(&self, plan_file: &Path) -> Result<IacPlanOutput, CloudError> {
        let engine_version = self.verify_engine().await?;
        let mut init_args: Vec<String> = ["init", "-input=false", "-no-color"]
            .map(String::from)
            .to_vec();
        if self.has_lock_file() {
            init_args.push("-lockfile=readonly".to_string());
        }
        init_args.extend(
            self.backend_config
                .iter()
                .map(|c| format!("-backend-config={c}")),
        );
        let init_args: Vec<&str> = init_args.iter().map(String::as_str).collect();
        self.run_checked_command(&init_args).await?;

        create_private_file(plan_file)?;
        // From here a stop leaves a plan file to delete.
        let made = |e| match e {
            CloudError::IacStopped { command, .. } => CloudError::IacStopped {
                command,
                plan_file: StoppedPlanFile::Deleted,
            },
            other => other,
        };
        let mut plan_args: Vec<String> = ["plan", "-input=false", "-lock=false", "-no-color"]
            .map(String::from)
            .to_vec();
        plan_args.extend(
            self.var_files
                .iter()
                .map(|f| format!("-var-file={}", f.display())),
        );
        plan_args.push(format!("-out={}", plan_file.display()));
        let plan_args: Vec<&str> = plan_args.iter().map(String::as_str).collect();
        self.run_checked_command(&plan_args).await.map_err(made)?;

        let plan_arg = plan_file.to_string_lossy().into_owned();
        let plan_json = self
            .run_checked_command(&["show", "-json", "-no-color", &plan_arg])
            .await
            .map_err(made)?;
        // None of it is shown: text around a plan may hold its values.
        if serde_json::from_str::<Value>(&plan_json).is_err() {
            return Err(CloudError::IacOutputNotJson {
                command: format!("{} show -json", self.engine.binary_name()),
                bytes: plan_json.len(),
            });
        }

        Ok(IacPlanOutput {
            engine: self.engine,
            engine_version,
            plan_json,
        })
    }

    /// Runs a command and returns its stdout, or an error carrying its stderr. Stdout never
    /// goes into the error: from `show -json` it is the plan, sensitive values and all.
    /// When it holds a plan anyway, the values the plan marks sensitive are hidden in the
    /// stderr text; otherwise stderr is shown as the engine wrote it.
    async fn run_checked_command(&self, args: &[&str]) -> Result<String, CloudError> {
        let (exit_code, stdout, stderr) = self.run_raw_command(args).await?;
        if exit_code != Some(0) {
            let stderr = stderr.trim();
            let detail = if stderr.is_empty() {
                "(no error output)".to_string()
            } else {
                hide_plan_secrets(stderr, &stdout).unwrap_or_else(|| stderr.to_string())
            };
            return Err(CloudError::IacCommandFailed {
                command: shown_command(self.engine.binary_name(), args),
                exit_code,
                stderr: detail,
            });
        }
        Ok(stdout)
    }

    /// Runs one engine command in its own process group. On the time limit or a stop, the
    /// whole group is killed and the engine reaped before this returns.
    async fn run_raw_command(
        &self,
        args: &[&str],
    ) -> Result<(Option<i32>, String, String), CloudError> {
        verify_safe_working_dir(&self.working_dir)?;
        let command = shown_command(self.engine.binary_name(), &args[..1]);
        if self.stop.as_ref().is_some_and(|stop| *stop.borrow()) {
            return Err(CloudError::IacStopped {
                command,
                plan_file: StoppedPlanFile::NotMade,
            });
        }

        let mut cmd = Command::new(&self.binary_path);
        cmd.args(args)
            .current_dir(&self.working_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .env_clear()
            .envs(engine_environment(std::env::vars_os(), &self.extra_env));
        // Its own process group, so everything it starts can be stopped with it.
        #[cfg(unix)]
        cmd.process_group(0);

        let mut child = cmd.spawn()?;
        let group = ProcessGroupKiller::new(child.id());
        let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
            unreachable!("stdout and stderr are piped");
        };
        enum OutputReadOutcome {
            Exited(std::io::Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>)>),
            OutputLimitExceeded(&'static str),
            TimedOut,
            Stopped,
        }
        let ended = {
            let run = async {
                let (status, out_res, err_res) = tokio::try_join!(
                    async {
                        child
                            .wait()
                            .await
                            .map_err(|e| (None::<&'static str>, e))
                    },
                    async {
                        read_bounded_async(stdout, MAX_ENGINE_OUTPUT_BYTES, "stdout").await
                    },
                    async {
                        read_bounded_async(stderr, MAX_ENGINE_OUTPUT_BYTES, "stderr").await
                    }
                )?;
                Ok::<_, (Option<&'static str>, std::io::Error)>((status, out_res, err_res))
            };
            tokio::select! {
                result = run => match result {
                    Ok(v) => OutputReadOutcome::Exited(Ok(v)),
                    Err((Some(stream_name), _)) => OutputReadOutcome::OutputLimitExceeded(stream_name),
                    Err((None, io_err)) => OutputReadOutcome::Exited(Err(io_err)),
                },
                _ = tokio::time::sleep(self.timeout) => OutputReadOutcome::TimedOut,
                _ = stop_requested(self.stop.clone()) => OutputReadOutcome::Stopped,
            }
        };
        match ended {
            OutputReadOutcome::Exited(result) => {
                group.disarm();
                let (status, out, err) = result?;
                Ok((
                    status.code(),
                    String::from_utf8_lossy(&out).into_owned(),
                    String::from_utf8_lossy(&err).into_owned(),
                ))
            }
            OutputReadOutcome::OutputLimitExceeded(stream_name) => {
                group.stop(&mut child).await;
                Err(CloudError::IacCommandFailed {
                    command,
                    exit_code: None,
                    stderr: format!(
                        "engine {stream_name} exceeded maximum captured output limit of {} MiB",
                        MAX_ENGINE_OUTPUT_BYTES / (1024 * 1024)
                    ),
                })
            }
            OutputReadOutcome::TimedOut => {
                group.stop(&mut child).await;
                Err(CloudError::IacCommandTimeout {
                    command,
                    timeout: format_engine_timeout(self.timeout),
                })
            }
            OutputReadOutcome::Stopped => {
                group.stop(&mut child).await;
                Err(CloudError::IacStopped {
                    command,
                    plan_file: StoppedPlanFile::NotMade,
                })
            }
        }
    }
}

/// Reads up to `limit` bytes from an async stream; fails immediately if the stream emits
/// more than `limit` bytes so callers can terminate a runaway child without OOM or deadlock.
async fn read_bounded_async<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    limit: usize,
    stream_name: &'static str,
) -> Result<Vec<u8>, (Option<&'static str>, std::io::Error)> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = reader
            .read(&mut chunk)
            .await
            .map_err(|e| (None::<&'static str>, e))?;
        if n == 0 {
            return Ok(out);
        }
        if out.len().saturating_add(n) > limit {
            return Err((
                Some(stream_name),
                std::io::Error::other(format!("{stream_name} exceeded {limit} byte limit")),
            ));
        }
        out.extend_from_slice(&chunk[..n]);
    }
}

// ---------------------------------------------------------------------------
// `.terraform.lock.hcl` Parser & Provider Archive Content-Addressed Verifier
// ---------------------------------------------------------------------------

/// Parsed `.terraform.lock.hcl` dependency lockfile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerraformLockfile {
    pub providers: Vec<LockedProvider>,
}

impl TerraformLockfile {
    /// Looks up a locked provider block by its canonical or case-insensitive registry address.
    pub fn provider(&self, address: &str) -> Option<&LockedProvider> {
        let needle = address.trim();
        self.providers
            .iter()
            .find(|p| p.address.eq_ignore_ascii_case(needle))
    }
}

/// Single `provider "<addr>" { ... }` block parsed from `.terraform.lock.hcl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedProvider {
    pub address: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub constraints: Option<String>,
    pub hashes: Vec<String>,
    pub zh_sha256_hex: Vec<String>,
    pub h1_hashes: Vec<String>,
}

/// Parses `.terraform.lock.hcl` `provider "<addr>" { version = "..." hashes = ["zh:<64hex>", "h1:..."] }`
/// blocks, strictly validating provider addresses and `zh:` SHA-256 hex digests.
pub fn parse_terraform_lock_hcl(source: &str) -> Result<TerraformLockfile, CloudError> {
    let tokens = lex_lockfile_tokens(source)?;
    let mut idx = 0usize;
    let mut providers = Vec::new();
    let mut seen_providers: BTreeSet<String> = BTreeSet::new();

    while idx < tokens.len() {
        let LockToken::Ident(block_kw) = &tokens[idx] else {
            return Err(CloudError::LockfileVerification {
                reason: format!("unexpected top-level token `{:?}` in lockfile", tokens[idx]),
            });
        };
        idx += 1;

        if block_kw != "provider" {
            return Err(CloudError::LockfileVerification {
                reason: format!(
                    "unsupported top-level block `{block_kw}` in `.terraform.lock.hcl` (expected `provider`)"
                ),
            });
        }

        let Some(LockToken::Str(address)) = tokens.get(idx).cloned() else {
            return Err(CloudError::LockfileVerification {
                reason: "expected quoted provider registry address after `provider`".to_string(),
            });
        };
        validate_provider_address(&address)?;
        if !seen_providers.insert(address.to_ascii_lowercase()) {
            return Err(CloudError::LockfileVerification {
                reason: format!("duplicate `provider \"{address}\"` block in `.terraform.lock.hcl`"),
            });
        }
        idx += 1;

        if !matches!(tokens.get(idx), Some(LockToken::LBrace)) {
            return Err(CloudError::LockfileVerification {
                reason: format!("expected `{{` opening `provider \"{address}\"` block"),
            });
        }
        idx += 1;

        let mut version: Option<String> = None;
        let mut constraints: Option<String> = None;
        let mut saw_hashes = false;
        let mut raw_hashes: Vec<String> = Vec::new();
        let mut zh_sha256_hex: Vec<String> = Vec::new();
        let mut h1_hashes: Vec<String> = Vec::new();

        while idx < tokens.len() && !matches!(tokens[idx], LockToken::RBrace) {
            let LockToken::Ident(attr_name) = &tokens[idx] else {
                return Err(CloudError::LockfileVerification {
                    reason: format!(
                        "expected attribute identifier inside `provider \"{address}\"`, got `{:?}`",
                        tokens[idx]
                    ),
                });
            };
            idx += 1;

            if !matches!(tokens.get(idx), Some(LockToken::Equals)) {
                return Err(CloudError::LockfileVerification {
                    reason: format!("expected `=` after `{attr_name}` in `provider \"{address}\"`"),
                });
            }
            idx += 1;

            match attr_name.as_str() {
                "version" => {
                    if version.is_some() {
                        return Err(CloudError::LockfileVerification {
                            reason: format!(
                                "duplicate `version` attribute in `provider \"{address}\"`"
                            ),
                        });
                    }
                    let Some(LockToken::Str(ver)) = tokens.get(idx).cloned() else {
                        return Err(CloudError::LockfileVerification {
                            reason: format!(
                                "`version` in `provider \"{address}\"` must be a string literal"
                            ),
                        });
                    };
                    if ver.trim().is_empty() {
                        return Err(CloudError::LockfileVerification {
                            reason: format!(
                                "`version` in `provider \"{address}\"` must not be empty"
                            ),
                        });
                    }
                    version = Some(ver);
                    idx += 1;
                }
                "constraints" => {
                    if constraints.is_some() {
                        return Err(CloudError::LockfileVerification {
                            reason: format!(
                                "duplicate `constraints` attribute in `provider \"{address}\"`"
                            ),
                        });
                    }
                    let Some(LockToken::Str(c)) = tokens.get(idx).cloned() else {
                        return Err(CloudError::LockfileVerification {
                            reason: format!(
                                "`constraints` in `provider \"{address}\"` must be a string literal"
                            ),
                        });
                    };
                    constraints = Some(c);
                    idx += 1;
                }
                "hashes" => {
                    if saw_hashes {
                        return Err(CloudError::LockfileVerification {
                            reason: format!(
                                "duplicate `hashes` attribute in `provider \"{address}\"`"
                            ),
                        });
                    }
                    saw_hashes = true;
                    if !matches!(tokens.get(idx), Some(LockToken::LBracket)) {
                        return Err(CloudError::LockfileVerification {
                            reason: format!(
                                "`hashes` in `provider \"{address}\"` must be a `[...]` list"
                            ),
                        });
                    }
                    idx += 1;
                    while idx < tokens.len() && !matches!(tokens[idx], LockToken::RBracket) {
                        let LockToken::Str(hash_entry) = &tokens[idx] else {
                            return Err(CloudError::LockfileVerification {
                                reason: format!(
                                    "hash entry in `provider \"{address}\"` must be a string literal"
                                ),
                            });
                        };
                        if let Some(hex_part) = hash_entry.strip_prefix("zh:") {
                            if hex_part.len() != 64
                                || !hex_part.bytes().all(|b| b.is_ascii_hexdigit())
                            {
                                return Err(CloudError::LockfileVerification {
                                    reason: format!(
                                        "invalid `zh:` SHA-256 hash `{hash_entry}` in `provider \"{address}\"` (expected 64 hex chars)"
                                    ),
                                });
                            }
                            zh_sha256_hex.push(hex_part.to_ascii_lowercase());
                        } else if let Some(b64_part) = hash_entry.strip_prefix("h1:") {
                            if b64_part.trim().is_empty() {
                                return Err(CloudError::LockfileVerification {
                                    reason: format!("empty `h1:` hash in `provider \"{address}\"`"),
                                });
                            }
                            h1_hashes.push(hash_entry.clone());
                        } else {
                            return Err(CloudError::LockfileVerification {
                                reason: format!(
                                    "unsupported hash scheme `{hash_entry}` in `provider \"{address}\"` (expected `zh:` or `h1:`)"
                                ),
                            });
                        }
                        raw_hashes.push(hash_entry.clone());
                        idx += 1;
                        if matches!(tokens.get(idx), Some(LockToken::Comma)) {
                            idx += 1;
                        }
                    }
                    if !matches!(tokens.get(idx), Some(LockToken::RBracket)) {
                        return Err(CloudError::LockfileVerification {
                            reason: format!(
                                "unclosed `hashes = [` list in `provider \"{address}\"`"
                            ),
                        });
                    }
                    idx += 1;
                }
                other => {
                    return Err(CloudError::LockfileVerification {
                        reason: format!("unknown attribute `{other}` in `provider \"{address}\"`"),
                    });
                }
            }
        }

        if !matches!(tokens.get(idx), Some(LockToken::RBrace)) {
            return Err(CloudError::LockfileVerification {
                reason: format!("unclosed `provider \"{address}\"` block"),
            });
        }
        idx += 1;

        let version = version.ok_or_else(|| CloudError::LockfileVerification {
            reason: format!("`provider \"{address}\"` is missing required `version` attribute"),
        })?;
        if raw_hashes.is_empty() {
            return Err(CloudError::LockfileVerification {
                reason: format!(
                    "`provider \"{address}\"` must declare at least one `hashes` entry"
                ),
            });
        }

        providers.push(LockedProvider {
            address,
            version,
            constraints,
            hashes: raw_hashes,
            zh_sha256_hex,
            h1_hashes,
        });
    }

    if providers.is_empty() {
        return Err(CloudError::LockfileVerification {
            reason: "`.terraform.lock.hcl` contains zero `provider` blocks".to_string(),
        });
    }

    Ok(TerraformLockfile { providers })
}

/// Verifies `archive_bytes` against the `zh:<64hex>` SHA-256 digests recorded in `locked_provider`
/// **before** any decompression or tar parsing occurs.
///
/// Returns the matched lowercase 64-char SHA-256 hex digest on success.
pub fn verify_provider_archive_sha256(
    archive_bytes: &[u8],
    locked_provider: &LockedProvider,
) -> Result<String, CloudError> {
    if locked_provider.zh_sha256_hex.is_empty() {
        return Err(CloudError::ArchiveVerification {
            reason: format!(
                "provider `{}` lock block contains no `zh:` SHA-256 archive hashes",
                locked_provider.address
            ),
        });
    }

    let actual_sha256 = sha256_hex(archive_bytes);
    let matched = locked_provider
        .zh_sha256_hex
        .iter()
        .any(|expected| constant_time_hex_eq(expected, &actual_sha256));

    if !matched {
        return Err(CloudError::ArchiveVerification {
            reason: format!(
                "provider `{}` archive SHA-256 mismatch: got `zh:{actual_sha256}`, not in locked `zh:` set",
                locked_provider.address
            ),
        });
    }

    Ok(actual_sha256)
}

/// Entry specification for building deterministic POSIX UStar `.tar.gz` provider archives
/// (used in reproducible local mirrors and security tests).
#[derive(Debug, Clone)]
pub struct ArchiveEntryInput {
    pub path: String,
    pub data: Vec<u8>,
    pub mode: u32,
    pub typeflag: u8,
    pub linkname: String,
}

impl ArchiveEntryInput {
    /// Creates a regular file (`typeflag = b'0'`) tar entry.
    pub fn regular_file(
        path: impl Into<String>,
        data: impl Into<Vec<u8>>,
        executable: bool,
    ) -> Self {
        Self {
            path: path.into(),
            data: data.into(),
            mode: if executable { 0o755 } else { 0o644 },
            typeflag: b'0',
            linkname: String::new(),
        }
    }

    /// Creates a symbolic link (`typeflag = b'2'`) tar entry.
    pub fn symlink_entry(path: impl Into<String>, target: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            data: Vec::new(),
            mode: 0o777,
            typeflag: b'2',
            linkname: target.into(),
        }
    }

    /// Creates a hard link (`typeflag = b'1'`) tar entry.
    pub fn hardlink_entry(path: impl Into<String>, target: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            data: Vec::new(),
            mode: 0o644,
            typeflag: b'1',
            linkname: target.into(),
        }
    }
}

/// Encodes `entries` into a standard 512-byte-aligned UStar `.tar.gz` byte stream.
pub fn build_ustar_gzip_archive(entries: &[ArchiveEntryInput]) -> Result<Vec<u8>, CloudError> {
    let mut tar_bytes: Vec<u8> = Vec::new();
    for entry in entries {
        let mut header = [0u8; 512];
        let name_bytes = entry.path.as_bytes();
        if name_bytes.len() > 100 {
            return Err(CloudError::InvalidInput {
                field: "archive_entry_path",
                reason: "entry path exceeds 100-byte UStar name field".to_string(),
            });
        }
        header[..name_bytes.len()].copy_from_slice(name_bytes);
        write_octal_field(&mut header[100..108], u64::from(entry.mode), 7);
        write_octal_field(&mut header[108..116], 0, 7);
        write_octal_field(&mut header[116..124], 0, 7);
        let payload_len = if entry.typeflag == b'0' || entry.typeflag == 0 {
            entry.data.len() as u64
        } else {
            0
        };
        write_octal_field(&mut header[124..136], payload_len, 11);
        write_octal_field(&mut header[136..148], 0, 11);
        header[148..156].fill(b' ');
        header[156] = entry.typeflag;
        let link_bytes = entry.linkname.as_bytes();
        let copy_link = link_bytes.len().min(100);
        header[157..157 + copy_link].copy_from_slice(&link_bytes[..copy_link]);
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");

        let checksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
        write_octal_field(&mut header[148..155], u64::from(checksum), 6);
        header[154] = 0;
        header[155] = b' ';

        tar_bytes.extend_from_slice(&header);
        if payload_len > 0 {
            tar_bytes.extend_from_slice(&entry.data);
            let rem = entry.data.len() % 512;
            if rem != 0 {
                tar_bytes.resize(tar_bytes.len() + (512 - rem), 0u8);
            }
        }
    }
    // Two 512-byte zero blocks mark end-of-archive.
    tar_bytes.resize(tar_bytes.len() + 1024, 0u8);

    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(&tar_bytes)?;
    Ok(encoder.finish()?)
}

/// Verifies `zh:` SHA-256 (when `locked_provider` is `Some`) **before** decompression,
/// decompresses `gzip_bytes` with a strict `<= 128 MiB` (`MAX_PROVIDER_ARCHIVE_DECOMPRESSED_BYTES`)
/// stream cap (`GzDecoder` + `Read::take`), and extracts UStar tar entries into `dest_dir`
/// while rejecting `..`, leading `/`, backslashes, NUL bytes, and symlink/hardlink/device entry types.
pub fn safe_unpack_gzip_tar_or_entries(
    gzip_bytes: &[u8],
    dest_dir: &Path,
    locked_provider: Option<&LockedProvider>,
) -> Result<Vec<PathBuf>, CloudError> {
    if let Some(provider) = locked_provider {
        verify_provider_archive_sha256(gzip_bytes, provider)?;
    }

    validate_non_symlink_destination(dest_dir)?;

    if gzip_bytes.is_empty() {
        return Err(CloudError::ArchiveVerification {
            reason: "provider gzip archive is empty".to_string(),
        });
    }

    let decoder = GzDecoder::new(gzip_bytes);
    let mut bounded_reader = decoder.take(MAX_PROVIDER_ARCHIVE_DECOMPRESSED_BYTES + 1);
    let mut decompressed = Vec::new();
    bounded_reader
        .read_to_end(&mut decompressed)
        .map_err(|e| CloudError::ArchiveVerification {
            reason: format!("invalid gzip stream: {e}"),
        })?;

    if decompressed.len() as u64 > MAX_PROVIDER_ARCHIVE_DECOMPRESSED_BYTES {
        return Err(CloudError::ArchiveVerification {
            reason: format!(
                "gzip decompression bomb blocked: payload exceeds {} MiB limit",
                MAX_PROVIDER_ARCHIVE_DECOMPRESSED_BYTES / (1024 * 1024)
            ),
        });
    }

    let parsed_entries = parse_and_validate_tar_stream(&decompressed)?;
    ensure_non_symlink_dir_created(dest_dir)?;

    let mut extracted_files = Vec::with_capacity(parsed_entries.len());
    for entry in parsed_entries {
        let mut cursor = dest_dir.to_path_buf();
        match entry.kind {
            ValidatedTarKind::Directory => {
                for seg in &entry.segments {
                    cursor.push(seg);
                    ensure_safe_subdir_step(&cursor)?;
                }
            }
            ValidatedTarKind::RegularFile { offset, len, mode } => {
                for seg in &entry.segments[..entry.segments.len() - 1] {
                    cursor.push(seg);
                    ensure_safe_subdir_step(&cursor)?;
                }
                let target_file = cursor.join(&entry.segments[entry.segments.len() - 1]);
                if let Ok(existing_meta) = fs::symlink_metadata(&target_file) {
                    if existing_meta.file_type().is_symlink() || existing_meta.is_dir() {
                        return Err(CloudError::UnsafePath {
                            path: target_file.display().to_string(),
                            reason: "refusing to overwrite symlink or directory during unpack"
                                .to_string(),
                        });
                    }
                }
                write_extracted_file_atomic(
                    &target_file,
                    &decompressed[offset..offset + len],
                    mode,
                )?;
                extracted_files.push(target_file);
            }
        }
    }

    Ok(extracted_files)
}

#[derive(Debug)]
enum ValidatedTarKind {
    Directory,
    RegularFile {
        offset: usize,
        len: usize,
        mode: u32,
    },
}

#[derive(Debug)]
struct ValidatedTarEntry {
    segments: Vec<String>,
    kind: ValidatedTarKind,
}

fn parse_and_validate_tar_stream(tar_bytes: &[u8]) -> Result<Vec<ValidatedTarEntry>, CloudError> {
    if tar_bytes.is_empty() || !tar_bytes.len().is_multiple_of(512) {
        return Err(CloudError::ArchiveVerification {
            reason: format!(
                "invalid tar stream length {} (must be a non-empty multiple of 512 bytes)",
                tar_bytes.len()
            ),
        });
    }

    let mut offset = 0usize;
    let mut entries = Vec::new();

    while offset + 512 <= tar_bytes.len() {
        let header = &tar_bytes[offset..offset + 512];
        if header.iter().all(|&b| b == 0) {
            break;
        }
        if entries.len() >= MAX_PROVIDER_ARCHIVE_ENTRIES {
            return Err(CloudError::ArchiveVerification {
                reason: format!(
                    "provider tar archive exceeds maximum entry count of {MAX_PROVIDER_ARCHIVE_ENTRIES}"
                ),
            });
        }

        verify_tar_header_checksum(header)?;

        let typeflag = header[156];
        let name_raw = read_tar_cstring_strict(&header[0..100], "tar entry name")?;
        let prefix_raw = if &header[257..262] == b"ustar" {
            read_tar_cstring_strict(&header[345..500], "tar UStar prefix")?
        } else {
            String::new()
        };

        let full_path = if prefix_raw.is_empty() {
            name_raw
        } else if name_raw.is_empty() {
            prefix_raw
        } else {
            format!("{prefix_raw}/{name_raw}")
        };

        // Block symlink ('2'), hardlink ('1'), character/block devices ('3'/'4'), FIFOs ('6'),
        // and PAX/GNU link/header overrides BEFORE any extraction!
        match typeflag {
            b'2' => {
                return Err(CloudError::UnsafePath {
                    path: full_path,
                    reason: "symlink tar entry (`typeflag = '2'`) is forbidden in provider archive"
                        .to_string(),
                });
            }
            b'1' => {
                return Err(CloudError::UnsafePath {
                    path: full_path,
                    reason:
                        "hardlink tar entry (`typeflag = '1'`) is forbidden in provider archive"
                            .to_string(),
                });
            }
            b'0' | 0 | b'5' => {}
            other => {
                return Err(CloudError::ArchiveVerification {
                    reason: format!(
                        "unsupported or unsafe tar entry type `{}` (0x{:02x}) for `{full_path}`",
                        other as char, other
                    ),
                });
            }
        }

        let is_dir = typeflag == b'5' || full_path.ends_with('/');
        let normalized_rel = full_path.trim_end_matches('/');
        let segments = validate_safe_archive_entry_path(normalized_rel, &full_path)?;

        let mode = parse_tar_octal(&header[100..108], "mode")? as u32;
        let size_u64 = parse_tar_octal(&header[124..136], "size")?;
        let size = usize::try_from(size_u64).map_err(|_| CloudError::ArchiveVerification {
            reason: format!("tar entry `{full_path}` size overflows usize"),
        })?;

        let data_start = offset + 512;
        let padded_size = size
            .checked_add((512 - (size % 512)) % 512)
            .ok_or_else(|| CloudError::ArchiveVerification {
                reason: format!("tar entry `{full_path}` padded size overflow"),
            })?;
        let next_offset =
            data_start
                .checked_add(padded_size)
                .ok_or_else(|| CloudError::ArchiveVerification {
                    reason: format!("tar entry `{full_path}` offset overflow"),
                })?;
        if next_offset > tar_bytes.len() {
            return Err(CloudError::ArchiveVerification {
                reason: format!(
                    "truncated tar payload for `{full_path}` (declared {size} bytes, exceeds stream end)"
                ),
            });
        }

        if is_dir {
            if size != 0 {
                return Err(CloudError::ArchiveVerification {
                    reason: format!("directory tar entry `{full_path}` must have size 0"),
                });
            }
            entries.push(ValidatedTarEntry {
                segments,
                kind: ValidatedTarKind::Directory,
            });
        } else {
            entries.push(ValidatedTarEntry {
                segments,
                kind: ValidatedTarKind::RegularFile {
                    offset: data_start,
                    len: size,
                    mode,
                },
            });
        }

        offset = next_offset;
    }

    Ok(entries)
}

fn verify_tar_header_checksum(header: &[u8]) -> Result<(), CloudError> {
    let stored = parse_tar_octal(&header[148..156], "checksum")?;
    let mut unsigned_sum = 0u64;
    let mut signed_sum = 0i64;
    for (idx, &b) in header.iter().enumerate() {
        if (148..156).contains(&idx) {
            unsigned_sum += u64::from(b' ');
            signed_sum += i64::from(b' ');
        } else {
            unsigned_sum += u64::from(b);
            signed_sum += i64::from(b as i8);
        }
    }
    if stored != unsigned_sum && stored as i64 != signed_sum {
        return Err(CloudError::ArchiveVerification {
            reason: format!(
                "tar header checksum mismatch (stored={stored}, computed={unsigned_sum})"
            ),
        });
    }
    Ok(())
}

fn read_tar_cstring_strict(field: &[u8], label: &str) -> Result<String, CloudError> {
    let first_nul = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    // Ensure all trailing bytes after the first NUL are also NUL so embedded `foo\0../evil`
    // tricks cannot hide behind C-string truncation.
    if field[first_nul..].iter().any(|&b| b != 0) {
        return Err(CloudError::UnsafePath {
            path: String::from_utf8_lossy(field).into_owned(),
            reason: format!("embedded NUL byte detected inside {label}"),
        });
    }
    let s =
        std::str::from_utf8(&field[..first_nul]).map_err(|_| CloudError::ArchiveVerification {
            reason: format!("{label} is not valid UTF-8"),
        })?;
    Ok(s.to_string())
}

fn parse_tar_octal(field: &[u8], label: &str) -> Result<u64, CloudError> {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    let raw = std::str::from_utf8(&field[..end])
        .map_err(|_| CloudError::ArchiveVerification {
            reason: format!("invalid UTF-8 in tar octal field `{label}`"),
        })?
        .trim_matches([' ', '\0']);
    if raw.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(raw, 8).map_err(|_| CloudError::ArchiveVerification {
        reason: format!("invalid octal value `{raw}` in tar `{label}` field"),
    })
}

fn validate_safe_archive_entry_path(
    normalized: &str,
    original: &str,
) -> Result<Vec<String>, CloudError> {
    if normalized.is_empty()
        || original.starts_with('/')
        || normalized.starts_with('/')
        || original.contains('\\')
        || original.contains('\0')
    {
        return Err(CloudError::UnsafePath {
            path: original.to_string(),
            reason: "archive entry path must be a non-empty relative POSIX path without leading `/` or `\\`"
                .to_string(),
        });
    }

    let mut segments = Vec::new();
    for raw_seg in normalized.split('/') {
        if raw_seg.is_empty() || raw_seg == "." || raw_seg == ".." {
            return Err(CloudError::UnsafePath {
                path: original.to_string(),
                reason: "archive entry path contains `.`, `..`, or empty traversal segment"
                    .to_string(),
            });
        }
        segments.push(raw_seg.to_string());
    }

    if segments.is_empty() {
        return Err(CloudError::UnsafePath {
            path: original.to_string(),
            reason: "archive entry path has zero segments".to_string(),
        });
    }

    Ok(segments)
}

fn write_octal_field(dst: &mut [u8], val: u64, digits: usize) {
    let formatted = format!("{val:0width$o}", width = digits);
    let bytes = formatted.as_bytes();
    let copy_len = bytes.len().min(digits);
    dst[..copy_len].copy_from_slice(&bytes[bytes.len() - copy_len..]);
    if copy_len < dst.len() {
        dst[copy_len] = 0;
    }
}

fn write_extracted_file_atomic(target: &Path, content: &[u8], mode: u32) -> Result<(), CloudError> {
    let parent = target.parent().ok_or_else(|| CloudError::UnsafePath {
        path: target.display().to_string(),
        reason: "target file has no parent directory".to_string(),
    })?;
    let seq = ARCHIVE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".mf_prov_tmp_{}_{}", std::process::id(), seq));

    let res = (|| -> std::io::Result<()> {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        f.write_all(content)?;
        f.flush()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let safe_mode = if mode & 0o111 != 0 { 0o755 } else { 0o644 };
            fs::set_permissions(&tmp_path, fs::Permissions::from_mode(safe_mode))?;
        }
        #[cfg(not(unix))]
        {
            let _ = mode;
        }
        fs::rename(&tmp_path, target)?;
        Ok(())
    })();

    if let Err(err) = res {
        let _ = fs::remove_file(&tmp_path);
        return Err(CloudError::Io(err));
    }
    Ok(())
}

fn ensure_safe_subdir_step(dir: &Path) -> Result<(), CloudError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(CloudError::UnsafePath {
                    path: dir.display().to_string(),
                    reason: "refusing to traverse symlinked directory during unpack".to_string(),
                });
            }
            if !meta.is_dir() {
                return Err(CloudError::UnsafePath {
                    path: dir.display().to_string(),
                    reason: "intermediate unpack path exists and is not a directory".to_string(),
                });
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(dir)?;
            Ok(())
        }
        Err(e) => Err(CloudError::Io(e)),
    }
}

#[cfg(target_os = "macos")]
fn is_macos_system_root_symlink(path: &Path) -> bool {
    let expected = match path.to_str() {
        Some("/var") => "private/var",
        Some("/tmp") => "private/tmp",
        Some("/etc") => "private/etc",
        _ => return false,
    };
    fs::read_link(path).is_ok_and(|target| target == Path::new(expected))
}

#[cfg(not(target_os = "macos"))]
fn is_macos_system_root_symlink(_path: &Path) -> bool {
    false
}

/// Walks `target` component-by-component from root down to the leaf so symlinked parent
/// directories are always caught and rejected (never short-circuiting on a real existing
/// child beneath a symlinked ancestor). Returns the ordered list of missing directory
/// paths to create from shallowest to deepest when `must_exist` is `false`.
fn walk_non_symlink_dir_components(
    target: &Path,
    label: &str,
    must_exist: bool,
) -> Result<Vec<PathBuf>, CloudError> {
    if target.as_os_str().is_empty() {
        return Err(CloudError::UnsafePath {
            path: String::new(),
            reason: format!("{label} must not be empty"),
        });
    }

    let abs_target = if target.is_absolute() {
        target.to_path_buf()
    } else {
        std::env::current_dir()?.join(target)
    };

    let mut cursor = PathBuf::new();
    let mut missing: Vec<PathBuf> = Vec::new();

    for comp in abs_target.components() {
        match comp {
            Component::Prefix(p) => cursor.push(p.as_os_str()),
            Component::RootDir => cursor.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !missing.is_empty() {
                    return Err(CloudError::UnsafePath {
                        path: target.display().to_string(),
                        reason: format!("{label} traverses `..` through a non-existent directory"),
                    });
                }
                cursor.pop();
            }
            Component::Normal(seg) => {
                cursor.push(seg);
                if !missing.is_empty() {
                    missing.push(cursor.clone());
                    continue;
                }
                match fs::symlink_metadata(&cursor) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            if is_macos_system_root_symlink(&cursor) {
                                continue;
                            }
                            return Err(CloudError::UnsafePath {
                                path: cursor.display().to_string(),
                                reason: format!("{label} must not traverse a symlink"),
                            });
                        }
                        if !meta.is_dir() {
                            return Err(CloudError::UnsafePath {
                                path: cursor.display().to_string(),
                                reason: format!("{label} path exists and is not a directory"),
                            });
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        if must_exist {
                            return Err(CloudError::UnsafePath {
                                path: target.display().to_string(),
                                reason: format!("{label} does not exist"),
                            });
                        }
                        missing.push(cursor.clone());
                    }
                    Err(e) => return Err(CloudError::Io(e)),
                }
            }
        }
    }

    Ok(missing)
}

fn validate_non_symlink_destination(dest_dir: &Path) -> Result<(), CloudError> {
    let _ = walk_non_symlink_dir_components(dest_dir, "destination directory", false)?;
    Ok(())
}

fn ensure_non_symlink_dir_created(dest_dir: &Path) -> Result<(), CloudError> {
    let missing = walk_non_symlink_dir_components(dest_dir, "destination directory", false)?;
    for dir in missing {
        fs::create_dir(&dir)?;
    }
    Ok(())
}

fn verify_safe_working_dir(working_dir: &Path) -> Result<(), CloudError> {
    let _ = walk_non_symlink_dir_components(working_dir, "working_dir", true)?;
    let dot_tf = working_dir.join(".terraform");
    if let Ok(tf_meta) = fs::symlink_metadata(&dot_tf) {
        if tf_meta.file_type().is_symlink() {
            return Err(CloudError::UnsafePath {
                path: dot_tf.display().to_string(),
                reason: "`.terraform` directory inside workspace must not be a symlink".to_string(),
            });
        }
    }
    Ok(())
}

fn validate_provider_address(addr: &str) -> Result<(), CloudError> {
    let trimmed = addr.trim();
    if trimmed.is_empty()
        || trimmed != addr
        || trimmed.starts_with('/')
        || trimmed.ends_with('/')
        || trimmed.contains("..")
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return Err(CloudError::LockfileVerification {
            reason: format!("invalid provider registry address `{addr}`"),
        });
    }
    let parts: Vec<&str> = trimmed.split('/').collect();
    if (parts.len() != 2 && parts.len() != 3)
        || parts.iter().any(|&seg| {
            seg.is_empty()
                || seg == "."
                || seg == ".."
                || !seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        })
    {
        return Err(CloudError::LockfileVerification {
            reason: format!(
                "provider registry address `{addr}` must match `[hostname/]namespace/type`"
            ),
        });
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LockToken {
    Ident(String),
    Str(String),
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Equals,
    Comma,
}

fn lex_lockfile_tokens(source: &str) -> Result<Vec<LockToken>, CloudError> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = Vec::new();

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'#' || (b == b'/' && i + 1 < len && bytes[i + 1] == b'/') {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            let mut closed = false;
            while i + 1 < len {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(CloudError::LockfileVerification {
                    reason: "unterminated `/* ... */` comment in `.terraform.lock.hcl`".to_string(),
                });
            }
            continue;
        }

        match b {
            b'{' => {
                out.push(LockToken::LBrace);
                i += 1;
            }
            b'}' => {
                out.push(LockToken::RBrace);
                i += 1;
            }
            b'[' => {
                out.push(LockToken::LBracket);
                i += 1;
            }
            b']' => {
                out.push(LockToken::RBracket);
                i += 1;
            }
            b'=' => {
                out.push(LockToken::Equals);
                i += 1;
            }
            b',' => {
                out.push(LockToken::Comma);
                i += 1;
            }
            b'"' => {
                i += 1;
                let mut val = String::new();
                let mut closed = false;
                while i < len {
                    let ch = bytes[i];
                    if ch == b'\\' {
                        if i + 1 >= len {
                            return Err(CloudError::LockfileVerification {
                                reason: "unterminated escape in `.terraform.lock.hcl` string"
                                    .to_string(),
                            });
                        }
                        let esc = match bytes[i + 1] {
                            b'"' => '"',
                            b'\\' => '\\',
                            b'n' => '\n',
                            b'r' => '\r',
                            b't' => '\t',
                            other => other as char,
                        };
                        val.push(esc);
                        i += 2;
                        continue;
                    }
                    if ch == b'\n' || ch == 0 {
                        return Err(CloudError::LockfileVerification {
                            reason: "raw newline or NUL inside `.terraform.lock.hcl` string"
                                .to_string(),
                        });
                    }
                    if ch == b'"' {
                        closed = true;
                        i += 1;
                        break;
                    }
                    let rest = &source[i..];
                    let next_char =
                        rest.chars()
                            .next()
                            .ok_or_else(|| CloudError::LockfileVerification {
                                reason: "invalid UTF-8 in `.terraform.lock.hcl`".to_string(),
                            })?;
                    val.push(next_char);
                    i += next_char.len_utf8();
                }
                if !closed {
                    return Err(CloudError::LockfileVerification {
                        reason: "unterminated string literal in `.terraform.lock.hcl`".to_string(),
                    });
                }
                out.push(LockToken::Str(val));
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let start = i;
                while i < len
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
                {
                    i += 1;
                }
                out.push(LockToken::Ident(source[start..i].to_string()));
            }
            other => {
                return Err(CloudError::LockfileVerification {
                    reason: format!(
                        "unexpected character `{}` in `.terraform.lock.hcl`",
                        other as char
                    ),
                });
            }
        }
    }

    Ok(out)
}

fn is_executable_regular_file(path: &Path) -> bool {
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

fn constant_time_hex_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (ba, bb) in a.bytes().zip(b.bytes()) {
        diff |= ba.to_ascii_lowercase() ^ bb.to_ascii_lowercase();
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loader_and_cli_args_variables_are_blocked() {
        for blocked in [
            "LD_PRELOAD",
            "LD_LIBRARY_PATH",
            "LD_AUDIT",
            "ld_preload",
            "DYLD_INSERT_LIBRARIES",
            "DYLD_FALLBACK_LIBRARY_PATH",
            "TF_CLI_ARGS",
            "TF_CLI_ARGS_plan",
            "tf_cli_args_init",
            "TF_CLI_CONFIG_FILE",
            "tf_cli_config_file",
            "TF_DATA_DIR",
            "TF_PLUGIN_CACHE_DIR",
            "TF_LOG_PATH",
            "GIT_SSH_COMMAND",
            "git_ssh_command",
            "GIT_EXEC_PATH",
            "GIT_CONFIG_PARAMETERS",
            "GIT_CONFIG_COUNT",
            "BASH_ENV",
            "ENV",
            "IFS",
        ] {
            assert!(is_blocked_engine_env(blocked), "{blocked}");
        }
        // Credentials and safe engine settings still pass through.
        for kept in [
            "TF_VAR_region",
            "TF_TOKEN_app_terraform_io",
            "TF_WORKSPACE",
            "TF_HTTP_PASSWORD",
            "AWS_SECRET_ACCESS_KEY",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "ARM_CLIENT_SECRET",
            "KUBECONFIG",
            "SSH_AUTH_SOCK",
            "CLOUDFLARE_API_TOKEN",
            "OLD_PATH",
            "TF_CLI_ARGSX",
        ] {
            assert!(!is_blocked_engine_env(kept), "{kept}");
        }
    }

    #[test]
    fn engine_environment_drops_blocked_names_whether_inherited_or_set() {
        let inherited = [
            ("HOME", "/home/u"),
            ("KUBECONFIG", "/home/u/.kube/config"),
            ("LD_PRELOAD", "/tmp/hook.so"),
            ("TF_CLI_ARGS_plan", "-destroy"),
            ("TF_IN_AUTOMATION", ""),
        ]
        .map(|(k, v)| (OsString::from(k), OsString::from(v)));
        let overrides = BTreeMap::from(
            [
                ("TF_VAR_x", "1"),
                ("DYLD_INSERT_LIBRARIES", "/tmp/hook.dylib"),
                ("TF_CLI_ARGS", "-no-color"),
                ("BAD=NAME", "v"),
            ]
            .map(|(k, v)| (k.to_string(), v.to_string())),
        );
        let env = engine_environment(inherited, &overrides);
        let names: Vec<_> = env
            .keys()
            .map(|k| k.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            [
                "CHECKPOINT_DISABLE",
                "HOME",
                "KUBECONFIG",
                "PATH",
                "TF_IN_AUTOMATION",
                "TF_VAR_x"
            ]
        );
        assert_eq!(env[OsStr::new("TF_IN_AUTOMATION")], "1");
        assert_eq!(env[OsStr::new("PATH")], DEFAULT_SAFE_PATH);
    }

    #[test]
    fn engine_timeout_needs_a_unit_and_more_than_zero() {
        assert_eq!(
            parse_engine_timeout("90s").unwrap(),
            Duration::from_secs(90)
        );
        assert_eq!(parse_engine_timeout("30m").unwrap(), DEFAULT_ENGINE_TIMEOUT);
        assert_eq!(
            parse_engine_timeout(" 2h ").unwrap(),
            Duration::from_secs(7200)
        );
        for bad in ["30", "0s", "1.5h", "10 m", "5d", "m", "", "-1s"] {
            assert!(parse_engine_timeout(bad).is_err(), "{bad}");
        }
        for text in ["90s", "30m", "2h"] {
            assert_eq!(
                format_engine_timeout(parse_engine_timeout(text).unwrap()),
                text
            );
        }
        // A limit set in code need not be whole seconds; it is shown as it is, not rounded.
        assert_eq!(format_engine_timeout(Duration::from_millis(1500)), "1500ms");
        assert_eq!(format_engine_timeout(Duration::from_millis(200)), "200ms");
    }

    #[cfg(unix)]
    #[test]
    fn module_dir_must_resolve_inside_the_repository() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(repo.join("infra/prod")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, repo.join("escape")).unwrap();
        std::os::unix::fs::symlink(repo.join("infra/prod"), repo.join("prod")).unwrap();

        for dir in [
            Path::new("../outside"),
            Path::new("infra/../../outside"),
            Path::new("escape"),
            outside.as_path(),
        ] {
            let err = resolve_module_dir(&repo, dir).unwrap_err();
            assert!(
                err.to_string().contains("outside the repository"),
                "{dir:?}: {err}"
            );
        }
        assert!(resolve_module_dir(&repo, Path::new("missing")).is_err());

        let canonical = fs::canonicalize(repo.join("infra/prod")).unwrap();
        for dir in ["infra/prod", "prod", "infra/./prod/", "./infra/prod"] {
            assert_eq!(
                resolve_module_dir(&repo, Path::new(dir)).unwrap(),
                ModuleDir {
                    path: canonical.clone(),
                    relative: "infra/prod".to_string()
                },
                "{dir}"
            );
        }
        assert_eq!(
            resolve_module_dir(&repo, Path::new(".")).unwrap().relative,
            "."
        );
    }

    #[cfg(unix)]
    #[test]
    fn plan_directory_is_open_to_the_current_user_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = private_temp_dir().unwrap();
        let mode = fs::metadata(dir.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn relative_engine_binary_path_is_made_absolute() {
        // The engine runs in the module directory, so a relative program path would be
        // looked up there; the located path must not depend on that.
        let found =
            locate_engine_binary(IacEngineKind::OpenTofu, Some(Path::new("/bin/sh"))).unwrap();
        assert_eq!(found, Path::new("/bin/sh"));
        let cwd = std::env::current_dir().unwrap();
        let tmp = tempfile::tempdir_in(&cwd).unwrap();
        let bin = tmp.path().join("tofu");
        fs::write(&bin, "#!/bin/sh\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        let relative = bin.strip_prefix(&cwd).unwrap();
        assert!(relative.is_relative());
        let found = locate_engine_binary(IacEngineKind::OpenTofu, Some(relative)).unwrap();
        assert!(found.is_absolute(), "{found:?}");
        assert_eq!(found, bin);
    }

    #[test]
    fn resolve_module_dir_rejects_parent_traversal_through_regular_file() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("README.md"), "doc\n").unwrap();
        let err = resolve_module_dir(tmp.path(), Path::new("README.md/..")).unwrap_err();
        assert!(matches!(err, CloudError::UnsafePath { .. }), "{err:?}");
    }

    #[cfg(unix)]
    #[test]
    fn ancestor_symlink_is_caught_even_when_existing_child_dir_sits_below_it() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        let real_child = outside.join("child");
        fs::create_dir_all(&real_child).unwrap();
        let symlink_parent = tmp.path().join("link-parent");
        std::os::unix::fs::symlink(&outside, &symlink_parent).unwrap();

        let existing_below_symlink = symlink_parent.join("child");
        let new_leaf_below_symlink = existing_below_symlink.join("new-leaf");

        assert!(matches!(
            verify_safe_working_dir(&existing_below_symlink),
            Err(CloudError::UnsafePath { .. })
        ));
        assert!(matches!(
            validate_non_symlink_destination(&existing_below_symlink),
            Err(CloudError::UnsafePath { .. })
        ));
        assert!(matches!(
            validate_non_symlink_destination(&new_leaf_below_symlink),
            Err(CloudError::UnsafePath { .. })
        ));
        assert!(matches!(
            ensure_non_symlink_dir_created(&new_leaf_below_symlink),
            Err(CloudError::UnsafePath { .. })
        ));
        assert!(!real_child.join("new-leaf").exists());
    }

    #[test]
    fn lockfile_parser_rejects_duplicate_provider_version_and_hashes() {
        let sha = "a".repeat(64);
        let dup_provider = format!(
            r#"
provider "registry.opentofu.org/hashicorp/aws" {{
  version = "5.0.0"
  hashes = ["zh:{sha}"]
}}
provider "registry.opentofu.org/hashicorp/aws" {{
  version = "5.1.0"
  hashes = ["zh:{sha}"]
}}
"#
        );
        let err = parse_terraform_lock_hcl(&dup_provider).unwrap_err();
        assert!(err.to_string().contains("duplicate `provider"), "{err}");

        let dup_version = format!(
            r#"
provider "registry.opentofu.org/hashicorp/aws" {{
  version = "5.0.0"
  version = "5.1.0"
  hashes = ["zh:{sha}"]
}}
"#
        );
        let err = parse_terraform_lock_hcl(&dup_version).unwrap_err();
        assert!(err.to_string().contains("duplicate `version`"), "{err}");

        let dup_hashes = format!(
            r#"
provider "registry.opentofu.org/hashicorp/aws" {{
  version = "5.0.0"
  hashes = ["zh:{sha}"]
  hashes = ["zh:{sha}"]
}}
"#
        );
        let err = parse_terraform_lock_hcl(&dup_hashes).unwrap_err();
        assert!(err.to_string().contains("duplicate `hashes`"), "{err}");
    }

    #[test]
    fn safe_unpack_rejects_tar_archives_exceeding_entry_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let entries: Vec<ArchiveEntryInput> = (0..=MAX_PROVIDER_ARCHIVE_ENTRIES)
            .map(|i| ArchiveEntryInput::regular_file(format!("f{i}.txt"), Vec::new(), false))
            .collect();
        let archive = build_ustar_gzip_archive(&entries).unwrap();
        let dest = tmp.path().join("too-many");
        let err = safe_unpack_gzip_tar_or_entries(&archive, &dest, None).unwrap_err();
        assert!(
            matches!(err, CloudError::ArchiveVerification { ref reason } if reason.contains("maximum entry count")),
            "{err:?}"
        );
        assert!(!dest.exists());
    }

    #[tokio::test]
    async fn bounded_async_output_reader_enforces_byte_cap() {
        let data = vec![b'x'; 2048];
        let ok = read_bounded_async(&data[..], 2048, "stdout")
            .await
            .expect("exact limit passes");
        assert_eq!(ok.len(), 2048);

        let err = read_bounded_async(&data[..], 1024, "stdout")
            .await
            .expect_err("exceeding limit fails");
        assert_eq!(err.0, Some("stdout"));
    }
}
