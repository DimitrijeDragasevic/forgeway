//! Live OpenTofu (`MPL-2.0`) and customer Terraform CLI driver (`product-plan.md §3.2`)
//! plus sandboxed `.terraform.lock.hcl` parser and `zh:` SHA-256 / gzip-bomb / tar-traversal
//! provider archive verifier.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use mf_protocol::sha256_hex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::Command;

use crate::CloudError;

/// Maximum permitted decompressed size for a provider archive (`128 MiB`), blocking
/// zip/gzip decompression bombs before any filesystem writes occur.
pub const MAX_PROVIDER_ARCHIVE_DECOMPRESSED_BYTES: u64 = 128 * 1024 * 1024;

const DEFAULT_IAC_COMMAND_TIMEOUT: Duration = Duration::from_secs(120);
const DEFAULT_SAFE_PATH: &str = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";

static ARCHIVE_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Host and cloud SDK environment variables safe to pass into read-only `tofu` / `terraform`
/// `init -backend=false`, `validate`, `plan -lock=false`, and `show -json` invocations.
const SAFE_IAC_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "TMPDIR",
    "TMP",
    "TEMP",
    "TZ",
    "LANG",
    "LC_ALL",
    "USER",
    "SYSTEMROOT",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
    "AWS_REGION",
    "AWS_DEFAULT_REGION",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AWS_WEB_IDENTITY_TOKEN_FILE",
    "AWS_ROLE_ARN",
    "AWS_PROFILE",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_CONFIG_FILE",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_PROJECT",
    "CLOUDSDK_CONFIG",
    "ARM_CLIENT_ID",
    "ARM_TENANT_ID",
    "ARM_SUBSCRIPTION_ID",
    "ARM_USE_OIDC",
    "ARM_OIDC_TOKEN",
];

/// Dynamic linker and CLI hook variables blocked even if passed in explicit overrides.
const FORBIDDEN_IAC_ENV_KEYS: &[&str] = &[
    "LD_PRELOAD",
    "LD_AUDIT",
    "LD_LIBRARY_PATH",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "DYLD_FALLBACK_LIBRARY_PATH",
    "DYLD_FRAMEWORK_PATH",
    "BASH_ENV",
    "ENV",
    "TF_CLI_ARGS",
    "TF_CLI_CONFIG_FILE",
];

/// Supported Infrastructure-as-Code CLI engines (`product-plan.md §3.2`).
///
/// Makefast defaults to OpenTofu (`MPL-2.0`) and drives a customer's own `terraform`
/// binary when explicitly selected, without shipping or embedding Terraform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IacEngineKind {
    OpenTofu,
    Terraform,
}

impl IacEngineKind {
    /// Standard executable basename for this IaC engine.
    pub fn binary_name(self) -> &'static str {
        match self {
            Self::OpenTofu => "tofu",
            Self::Terraform => "terraform",
        }
    }
}

impl fmt::Display for IacEngineKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.binary_name())
    }
}

/// Discovers a usable `tofu` (preferred default) or customer `terraform` executable.
///
/// - When `explicit_path` is `Some(path)`, verifies `path` exists and is an executable regular file.
/// - Otherwise searches `PATH` (plus standard `/opt/homebrew/bin` and `/usr/local/bin` directories),
///   trying `preferred` (defaulting to [`IacEngineKind::OpenTofu`]) first and falling back to the
///   alternate engine when available.
pub fn discover_iac_binary(
    preferred: Option<IacEngineKind>,
    explicit_path: Option<&Path>,
) -> Result<(IacEngineKind, PathBuf), CloudError> {
    if let Some(path) = explicit_path {
        if path.as_os_str().is_empty() {
            return Err(CloudError::InvalidInput {
                field: "explicit_path",
                reason: "IaC binary path must not be empty".to_string(),
            });
        }
        if !is_executable_regular_file(path) {
            return Err(CloudError::IacBinaryNotFound {
                reason: format!(
                    "explicit IaC binary `{}` does not exist or is not executable",
                    path.display()
                ),
            });
        }
        let detected = preferred.unwrap_or_else(|| infer_engine_from_path(path));
        return Ok((detected, path.to_path_buf()));
    }

    let search_order = match preferred {
        Some(IacEngineKind::Terraform) => [IacEngineKind::Terraform, IacEngineKind::OpenTofu],
        Some(IacEngineKind::OpenTofu) | None => [IacEngineKind::OpenTofu, IacEngineKind::Terraform],
    };

    let mut search_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|raw| std::env::split_paths(&raw).collect())
        .unwrap_or_default();
    for fallback_dir in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"] {
        let pb = PathBuf::from(fallback_dir);
        if !search_dirs.contains(&pb) {
            search_dirs.push(pb);
        }
    }

    for kind in search_order {
        let bin_name = if cfg!(windows) {
            format!("{}.exe", kind.binary_name())
        } else {
            kind.binary_name().to_string()
        };
        for dir in &search_dirs {
            let candidate = dir.join(&bin_name);
            if is_executable_regular_file(&candidate) {
                return Ok((kind, candidate));
            }
        }
    }

    Err(CloudError::IacBinaryNotFound {
        reason: "neither `tofu` nor `terraform` executable was found in PATH".to_string(),
    })
}

/// Captured stdout, stderr, and wall-clock timing of a completed IaC CLI invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IacCommandOutput {
    pub engine: IacEngineKind,
    pub args: Vec<String>,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
}

/// Structured output returned by `tofu validate -json -no-color` / `terraform validate -json -no-color`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IacValidationResult {
    pub valid: bool,
    pub error_count: u64,
    pub warning_count: u64,
    #[serde(default)]
    pub diagnostics: Vec<Value>,
    pub raw_json: String,
    pub duration_ms: u64,
}

/// End-to-end result of running `init` -> `validate` -> `plan -out=...` -> `show -json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IacPlanPipelineOutput {
    pub engine: IacEngineKind,
    pub validation: IacValidationResult,
    pub plan_json: String,
}

/// Sandboxed async subprocess driver for `tofu` and `terraform` workspaces.
#[derive(Debug, Clone)]
pub struct IacWorkspaceDriver {
    engine: IacEngineKind,
    binary_path: PathBuf,
    working_dir: PathBuf,
    timeout: Duration,
    extra_env: BTreeMap<String, String>,
}

impl IacWorkspaceDriver {
    /// Creates a new [`IacWorkspaceDriver`] after verifying `working_dir` is a real
    /// non-symlink directory and `binary_path` is an executable file.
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
                    "IaC binary `{}` does not exist or is not executable",
                    binary_path.display()
                ),
            });
        }
        verify_safe_working_dir(&working_dir)?;

        Ok(Self {
            engine,
            binary_path,
            working_dir,
            timeout: DEFAULT_IAC_COMMAND_TIMEOUT,
            extra_env: BTreeMap::new(),
        })
    }

    /// Discovers `tofu` / `terraform` via [`discover_iac_binary`] and binds it to `working_dir`.
    pub fn discover(
        working_dir: impl Into<PathBuf>,
        preferred: Option<IacEngineKind>,
        explicit_binary: Option<&Path>,
    ) -> Result<Self, CloudError> {
        let (engine, binary_path) = discover_iac_binary(preferred, explicit_binary)?;
        Self::new(engine, binary_path, working_dir)
    }

    /// Overrides the per-command wall-clock timeout (default `120s`).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Injects an explicit environment variable (e.g. `TF_VAR_*` or endpoint overrides).
    /// Forbidden dynamic-linker / CLI-hook variables (`LD_PRELOAD`, `DYLD_*`, `TF_CLI_ARGS`)
    /// are automatically stripped before spawning.
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.extra_env.insert(key.into(), value.into());
        self
    }

    /// Returns the configured [`IacEngineKind`].
    pub fn engine(&self) -> IacEngineKind {
        self.engine
    }

    /// Returns the resolved IaC binary path.
    pub fn binary_path(&self) -> &Path {
        &self.binary_path
    }

    /// Returns the validated workspace directory.
    pub fn working_dir(&self) -> &Path {
        &self.working_dir
    }

    /// Returns the per-subcommand wall-clock timeout.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Executes `<bin> init -backend=false -input=false -no-color`.
    pub async fn init(&self) -> Result<IacCommandOutput, CloudError> {
        self.run_checked_command(&["init", "-backend=false", "-input=false", "-no-color"])
            .await
    }

    /// Executes `<bin> validate -json -no-color` and parses the JSON diagnostics report.
    pub async fn validate(&self) -> Result<IacValidationResult, CloudError> {
        let (exit_code, stdout, stderr, duration_ms) = self
            .run_raw_command(&["validate", "-json", "-no-color"])
            .await?;

        if let Ok(parsed) = serde_json::from_str::<Value>(&stdout) {
            if let Some(valid) = parsed.get("valid").and_then(Value::as_bool) {
                let error_count = parsed
                    .get("error_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(u64::from(!valid));
                let warning_count = parsed
                    .get("warning_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let diagnostics = parsed
                    .get("diagnostics")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                return Ok(IacValidationResult {
                    valid,
                    error_count,
                    warning_count,
                    diagnostics,
                    raw_json: stdout,
                    duration_ms,
                });
            }
        }

        Err(CloudError::IacCommandFailed {
            command: format!("{} validate -json -no-color", self.engine),
            exit_code,
            stderr: if stderr.trim().is_empty() {
                stdout.trim().to_string()
            } else {
                stderr.trim().to_string()
            },
        })
    }

    /// Executes `<bin> plan -input=false -lock=false -no-color -out=<plan_file>`.
    pub async fn plan(&self, plan_file: &Path) -> Result<IacCommandOutput, CloudError> {
        let resolved_plan = self.resolve_safe_plan_file(plan_file)?;
        if let Ok(meta) = fs::symlink_metadata(&resolved_plan) {
            if meta.file_type().is_symlink() || meta.is_dir() {
                return Err(CloudError::UnsafePath {
                    path: resolved_plan.display().to_string(),
                    reason: "plan output path must not be a symlink or directory".to_string(),
                });
            }
        }
        let out_flag = format!("-out={}", resolved_plan.display());
        self.run_checked_command(&[
            "plan",
            "-input=false",
            "-lock=false",
            "-no-color",
            &out_flag,
        ])
        .await
    }

    /// Executes `<bin> show -json -no-color <plan_file>` and returns the validated JSON plan string.
    pub async fn show_plan_json(&self, plan_file: &Path) -> Result<String, CloudError> {
        let resolved_plan = self.resolve_safe_plan_file(plan_file)?;
        let meta = fs::symlink_metadata(&resolved_plan).map_err(|_| CloudError::UnsafePath {
            path: resolved_plan.display().to_string(),
            reason: "binary plan file does not exist".to_string(),
        })?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(CloudError::UnsafePath {
                path: resolved_plan.display().to_string(),
                reason: "binary plan file must be a regular non-symlink file".to_string(),
            });
        }

        let plan_arg = resolved_plan.to_string_lossy().into_owned();
        let output = self
            .run_checked_command(&["show", "-json", "-no-color", &plan_arg])
            .await?;

        let _: Value = serde_json::from_str(&output.stdout)?;
        Ok(output.stdout)
    }

    /// Runs the complete read-only verification pipeline (`init` -> `validate` -> `plan` -> `show -json`),
    /// failing closed if `validate` reports errors.
    pub async fn run_full_plan_pipeline(&self) -> Result<IacPlanPipelineOutput, CloudError> {
        self.init().await?;
        let validation = self.validate().await?;
        if !validation.valid {
            return Err(CloudError::HclValidation {
                context: format!(" in `{}`", self.working_dir.display()),
                reason: format!(
                    "`{} validate` reported {} error(s)",
                    self.engine, validation.error_count
                ),
            });
        }

        let plan_rel = Path::new("makefast.tfplan");
        self.plan(plan_rel).await?;
        let plan_json = self.show_plan_json(plan_rel).await?;

        let resolved_plan = self.working_dir.join(plan_rel);
        let _ = fs::remove_file(resolved_plan);

        Ok(IacPlanPipelineOutput {
            engine: self.engine,
            validation,
            plan_json,
        })
    }

    fn resolve_safe_plan_file(&self, plan_file: &Path) -> Result<PathBuf, CloudError> {
        let raw_str = plan_file.to_string_lossy();
        if raw_str.is_empty() || raw_str.contains('\0') {
            return Err(CloudError::UnsafePath {
                path: raw_str.into_owned(),
                reason: "plan_file must not be empty or contain NUL".to_string(),
            });
        }
        for comp in plan_file.components() {
            if matches!(comp, Component::ParentDir) {
                return Err(CloudError::UnsafePath {
                    path: raw_str.into_owned(),
                    reason: "`..` traversal in plan_file is forbidden".to_string(),
                });
            }
        }

        if plan_file.is_absolute() {
            Ok(plan_file.to_path_buf())
        } else {
            Ok(self.working_dir.join(plan_file))
        }
    }

    async fn run_checked_command(&self, args: &[&str]) -> Result<IacCommandOutput, CloudError> {
        let (exit_code, stdout, stderr, duration_ms) = self.run_raw_command(args).await?;
        if exit_code != Some(0) {
            let detail = if stderr.trim().is_empty() {
                stdout.trim().to_string()
            } else {
                stderr.trim().to_string()
            };
            return Err(CloudError::IacCommandFailed {
                command: format!("{} {}", self.engine, args.join(" ")),
                exit_code,
                stderr: detail,
            });
        }
        Ok(IacCommandOutput {
            engine: self.engine,
            args: args.iter().map(|s| (*s).to_string()).collect(),
            stdout,
            stderr,
            duration_ms,
        })
    }

    async fn run_raw_command(
        &self,
        args: &[&str],
    ) -> Result<(Option<i32>, String, String, u64), CloudError> {
        verify_safe_working_dir(&self.working_dir)?;

        let mut cmd = Command::new(&self.binary_path);
        cmd.args(args)
            .current_dir(&self.working_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .env_clear();

        let mut has_path = false;
        for key in SAFE_IAC_ENV_ALLOWLIST {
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

        cmd.env("TF_IN_AUTOMATION", "1");
        cmd.env("CHECKPOINT_DISABLE", "1");

        for (k, v) in &self.extra_env {
            let trimmed = k.trim();
            if trimmed.is_empty()
                || trimmed.contains('=')
                || trimmed.contains('\0')
                || v.contains('\0')
            {
                continue;
            }
            if FORBIDDEN_IAC_ENV_KEYS.iter().any(|blocked| {
                trimmed.eq_ignore_ascii_case(blocked)
                    || trimmed.to_ascii_uppercase().starts_with("TF_CLI_ARGS_")
            }) {
                continue;
            }
            cmd.env(trimmed, v);
        }

        let command_label = format!("{} {}", self.engine, args.join(" "));
        let started = Instant::now();
        let output = tokio::time::timeout(self.timeout, cmd.output())
            .await
            .map_err(|_| CloudError::IacCommandTimeout {
                command: command_label,
                timeout_ms: self.timeout.as_millis() as u64,
            })??;
        let duration_ms = started.elapsed().as_millis() as u64;

        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        Ok((output.status.code(), stdout, stderr, duration_ms))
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
        idx += 1;

        if !matches!(tokens.get(idx), Some(LockToken::LBrace)) {
            return Err(CloudError::LockfileVerification {
                reason: format!("expected `{{` opening `provider \"{address}\"` block"),
            });
        }
        idx += 1;

        let mut version: Option<String> = None;
        let mut constraints: Option<String> = None;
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

fn validate_non_symlink_destination(dest_dir: &Path) -> Result<(), CloudError> {
    if dest_dir.as_os_str().is_empty() {
        return Err(CloudError::UnsafePath {
            path: String::new(),
            reason: "dest_dir must not be empty".to_string(),
        });
    }
    for ancestor in dest_dir.ancestors() {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        match fs::symlink_metadata(ancestor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(CloudError::UnsafePath {
                        path: ancestor.display().to_string(),
                        reason: "destination directory must not be a symlink".to_string(),
                    });
                }
                if !meta.is_dir() {
                    return Err(CloudError::UnsafePath {
                        path: ancestor.display().to_string(),
                        reason: "destination path exists and is not a directory".to_string(),
                    });
                }
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(CloudError::Io(e)),
        }
    }
    Ok(())
}

fn ensure_non_symlink_dir_created(dest_dir: &Path) -> Result<(), CloudError> {
    let mut missing: Vec<&Path> = Vec::new();
    for ancestor in dest_dir.ancestors() {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        match fs::symlink_metadata(ancestor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(CloudError::UnsafePath {
                        path: ancestor.display().to_string(),
                        reason: "destination directory must not be a symlink".to_string(),
                    });
                }
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => missing.push(ancestor),
            Err(e) => return Err(CloudError::Io(e)),
        }
    }
    for dir in missing.into_iter().rev() {
        fs::create_dir(dir)?;
    }
    Ok(())
}

fn verify_safe_working_dir(working_dir: &Path) -> Result<(), CloudError> {
    if working_dir.as_os_str().is_empty() {
        return Err(CloudError::UnsafePath {
            path: String::new(),
            reason: "working_dir must not be empty".to_string(),
        });
    }
    let meta = fs::symlink_metadata(working_dir).map_err(|_| CloudError::UnsafePath {
        path: working_dir.display().to_string(),
        reason: "working_dir does not exist".to_string(),
    })?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(CloudError::UnsafePath {
            path: working_dir.display().to_string(),
            reason: "working_dir must be a real directory, not a symlink".to_string(),
        });
    }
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

fn infer_engine_from_path(path: &Path) -> IacEngineKind {
    let lower = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if lower.contains("terraform") {
        IacEngineKind::Terraform
    } else {
        IacEngineKind::OpenTofu
    }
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
