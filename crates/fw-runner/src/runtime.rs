//! Recorded workflow bundle, isolation runtime driver, secret-reference redactor,
//! and local/cloud deterministic replay verifier.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::sync::atomic::{AtomicU64, Ordering};

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use fw_fork::ShadowMasker;
use fw_gate::ReceiptSigner;
use fw_protocol::{now_utc_rfc3339, sha256_hex, DsseEnvelope, WorkflowJobRunReport};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::executor::{execute_workflow_job_with_context, JobExecutionOverrides};
use crate::reapi_cache::{RecordedProxyExchange, RecordingHttpProxy};
use crate::slsa::{
    compute_directory_manifest_sha256, verify_slsa_provenance, SlsaInTotoStatement,
    SLSA_PROVENANCE_V1_TYPE,
};
use crate::standin::start_actions_standin_server;
use crate::workflow::parse_workflow_str;
use crate::RunnerError;

static BUNDLE_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Maximum serialized JSON size accepted by [`RecordedWorkflowBundle::load_from_file`] (32 MiB).
pub const MAX_RECORDED_BUNDLE_BYTES: u64 = 32 * 1024 * 1024;

const SECRET_ENV_PREFIXES: &[&str] = &[
    "AWS_",
    "GOOGLE_",
    "GCLOUD_",
    "CLOUDSDK_",
    "AZURE_",
    "ARM_",
    "KUBE",
    "GITHUB_TOKEN",
    "GH_",
    "GITLAB_",
    "BITBUCKET_",
    "ANTHROPIC_",
    "OPENAI_",
    "GEMINI_",
    "VERTEX_",
    "BEDROCK_",
    "SSH_",
    "GPG_",
    "VAULT_",
    "STRIPE_",
    "SLACK_",
];

const SECRET_ENV_SUBSTRINGS: &[&str] = &[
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

/// Validated `sha256:<64hex>` OCI/VM machine image digest used identically across
/// laptop, customer cluster, and cloud runners.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PinnedImageDigest(String);

impl PinnedImageDigest {
    /// Parses and validates an immutable `sha256:<64hex>` digest string (rejecting mutable tags
    /// such as `:latest` or truncated hashes).
    pub fn parse(raw: &str) -> Result<Self, RunnerError> {
        let trimmed = raw.trim();
        let Some(hex_part) = trimmed.strip_prefix("sha256:") else {
            return Err(RunnerError::InvalidRuntimeSpec(format!(
                "pinned_image_digest `{raw}` must start with `sha256:` (mutable tags are forbidden)"
            )));
        };
        if hex_part.len() != 64 || !hex_part.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(RunnerError::InvalidRuntimeSpec(format!(
                "pinned_image_digest `{raw}` must contain exactly 64 hex characters after `sha256:`"
            )));
        }
        Ok(Self(format!("sha256:{}", hex_part.to_ascii_lowercase())))
    }

    /// Computes a `sha256:<64hex>` digest directly from raw image manifest bytes.
    pub fn from_manifest_bytes(bytes: &[u8]) -> Self {
        Self(format!("sha256:{}", sha256_hex(bytes)))
    }

    /// Returns the canonical `sha256:<64hex>` string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PinnedImageDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for PinnedImageDigest {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::str::FromStr for PinnedImageDigest {
    type Err = RunnerError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}

impl TryFrom<&str> for PinnedImageDigest {
    type Error = RunnerError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl TryFrom<String> for PinnedImageDigest {
    type Error = RunnerError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl Serialize for PinnedImageDigest {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for PinnedImageDigest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Isolation runtime driver backend across laptop and cloud environments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationRuntimeKind {
    HostCow,
    LinuxBubblewrap,
    MacosSeatbelt,
    AppleVzLima,
    CloudHypervisor,
    CrunContainer,
}

/// Hardware, network, and pinned machine-image specification for a workflow job run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IsolationRuntimeSpec {
    pub kind: IsolationRuntimeKind,
    pub pinned_image_digest: PinnedImageDigest,
    pub vcpus: u16,
    pub memory_mib: u32,
    pub network_sealed: bool,
}

impl IsolationRuntimeSpec {
    /// Constructs and validates an [`IsolationRuntimeSpec`].
    pub fn new(
        kind: IsolationRuntimeKind,
        pinned_image_digest: PinnedImageDigest,
        vcpus: u16,
        memory_mib: u32,
        network_sealed: bool,
    ) -> Result<Self, RunnerError> {
        let spec = Self {
            kind,
            pinned_image_digest,
            vcpus,
            memory_mib,
            network_sealed,
        };
        spec.validate()?;
        Ok(spec)
    }

    /// Validates resource bounds and `sha256:<64hex>` image digest invariants.
    pub fn validate(&self) -> Result<(), RunnerError> {
        let _ = PinnedImageDigest::parse(self.pinned_image_digest.as_str())?;
        if self.vcpus == 0 || self.vcpus > 256 {
            return Err(RunnerError::InvalidRuntimeSpec(format!(
                "vcpus must be in 1..=256, got {}",
                self.vcpus
            )));
        }
        if self.memory_mib < 64 || self.memory_mib > 1_048_576 {
            return Err(RunnerError::InvalidRuntimeSpec(format!(
                "memory_mib must be in 64..=1048576, got {}",
                self.memory_mib
            )));
        }
        Ok(())
    }
}

/// Validates a Lima VM name to prevent `limactl shell` option injection (`--...`) or invalid characters.
pub fn validate_lima_vm_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Detects a running Lima VM via `limactl list --format '{{.Name}}\t{{.Status}}'` on macOS.
pub fn detect_running_lima_vm() -> Option<String> {
    if !cfg!(target_os = "macos") || !binary_exists_in_path("limactl") {
        return None;
    }
    let output = StdCommand::new("limactl")
        .args(["list", "--format", "{{.Name}}\t{{.Status}}"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        let mut parts = line.split_whitespace();
        let Some(name) = parts.next() else {
            continue;
        };
        let Some(status) = parts.next() else {
            continue;
        };
        if status.eq_ignore_ascii_case("Running") && validate_lima_vm_name(name) {
            return Some(name.to_string());
        }
    }
    None
}

/// Reports whether the current host supports executing jobs with `kind`.
pub fn is_runtime_host_supported(kind: IsolationRuntimeKind) -> bool {
    match kind {
        IsolationRuntimeKind::MacosSeatbelt => {
            cfg!(target_os = "macos") && Path::new("/usr/bin/sandbox-exec").exists()
        }
        IsolationRuntimeKind::LinuxBubblewrap => {
            cfg!(target_os = "linux") && binary_exists_in_path("bwrap")
        }
        IsolationRuntimeKind::HostCow => true,
        IsolationRuntimeKind::AppleVzLima => {
            cfg!(target_os = "macos") && detect_running_lima_vm().is_some()
        }
        // CloudHypervisor and CrunContainer local execution drivers are not yet implemented
        // and fail closed in the executor rather than falling back to an unsandboxed host shell.
        IsolationRuntimeKind::CloudHypervisor | IsolationRuntimeKind::CrunContainer => false,
    }
}

/// Detects the preferred local isolation runtime available on the current host.
pub fn detect_preferred_local_runtime() -> IsolationRuntimeKind {
    if cfg!(target_os = "macos") {
        if Path::new("/usr/bin/sandbox-exec").exists() {
            IsolationRuntimeKind::MacosSeatbelt
        } else if detect_running_lima_vm().is_some() {
            IsolationRuntimeKind::AppleVzLima
        } else {
            IsolationRuntimeKind::HostCow
        }
    } else if cfg!(target_os = "linux") && binary_exists_in_path("bwrap") {
        IsolationRuntimeKind::LinuxBubblewrap
    } else {
        IsolationRuntimeKind::HostCow
    }
}

/// Opaque secret reference persisted in a [`RecordedWorkflowBundle`].
///
/// Stores **only** `{ name, value_sha256 }` and never persists raw secret plaintext.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SecretReference {
    pub name: String,
    pub value_sha256: String,
}

impl SecretReference {
    /// Creates a [`SecretReference`] by hashing `raw_secret_value` with SHA-256 and
    /// immediately discarding the plaintext secret.
    pub fn from_secret(
        name: impl Into<String>,
        raw_secret_value: &str,
    ) -> Result<Self, RunnerError> {
        let trimmed_name = name.into().trim().to_string();
        if trimmed_name.is_empty() || trimmed_name.contains('=') || trimmed_name.contains('\0') {
            return Err(RunnerError::InvalidRecordingBundle(format!(
                "invalid secret reference name `{trimmed_name}`"
            )));
        }
        Ok(Self {
            name: trimmed_name,
            value_sha256: sha256_hex(raw_secret_value.as_bytes()),
        })
    }

    /// Validates that `name` is well-formed and `value_sha256` is an exact 64-char hex digest.
    pub fn validate(&self) -> Result<(), RunnerError> {
        if self.name.trim().is_empty() || self.name.contains('=') || self.name.contains('\0') {
            return Err(RunnerError::InvalidRecordingBundle(format!(
                "invalid secret reference name `{}`",
                self.name
            )));
        }
        if self.value_sha256.len() != 64
            || !self.value_sha256.chars().all(|c| c.is_ascii_hexdigit())
        {
            return Err(RunnerError::InvalidRecordingBundle(format!(
                "secret reference `{}` has invalid value_sha256 (expected 64 hex chars)",
                self.name
            )));
        }
        Ok(())
    }
}

/// Portable, secret-free recording of a workflow job run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordedWorkflowBundle {
    pub recording_id: String,
    pub recorded_at_utc: String,
    pub workflow_yaml: String,
    pub job_id: String,
    pub commit_sha: String,
    pub runtime: IsolationRuntimeSpec,
    /// Actual host runtime executed during recording (may differ from `runtime.kind` when
    /// recording a cloud/VM spec on a local host fallback).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executed_runtime: Option<IsolationRuntimeKind>,
    #[serde(default)]
    pub inputs: BTreeMap<String, String>,
    #[serde(default)]
    pub safe_env: BTreeMap<String, String>,
    #[serde(default)]
    pub secret_refs: Vec<SecretReference>,
    #[serde(default)]
    pub cache_entries: BTreeMap<String, String>,
    #[serde(default)]
    pub recorded_network_exchanges: Vec<RecordedProxyExchange>,
    pub initial_report: WorkflowJobRunReport,
    #[serde(default)]
    pub recorded_workspace_sha256: String,
}

impl RecordedWorkflowBundle {
    /// Validates structural, cryptographic-digest, and secret-free invariants on the bundle.
    pub fn validate(&self) -> Result<(), RunnerError> {
        if self.recording_id.trim().is_empty() {
            return Err(RunnerError::InvalidRecordingBundle(
                "recording_id must not be empty".to_string(),
            ));
        }
        if self.workflow_yaml.trim().is_empty() {
            return Err(RunnerError::InvalidRecordingBundle(
                "workflow_yaml must not be empty".to_string(),
            ));
        }
        if self.job_id.trim().is_empty() {
            return Err(RunnerError::InvalidRecordingBundle(
                "job_id must not be empty".to_string(),
            ));
        }
        validate_commit_sha(&self.commit_sha)?;
        self.runtime.validate()?;

        let masker = ShadowMasker::new("fw-recorded-bundle-guard");
        for (k, v) in &self.safe_env {
            if is_secret_env_key(k) {
                return Err(RunnerError::InvalidRecordingBundle(format!(
                    "safe_env must not contain secret environment key `{k}`"
                )));
            }
            let (_, _, secrets) = masker.mask_str(v);
            if secrets > 0 {
                return Err(RunnerError::InvalidRecordingBundle(format!(
                    "safe_env value for `{k}` embeds a raw credential/token"
                )));
            }
        }
        for sr in &self.secret_refs {
            sr.validate()?;
        }
        for key in self.cache_entries.keys() {
            validate_cache_entry_key(key)?;
        }
        for ex in &self.recorded_network_exchanges {
            if ex.method.trim().is_empty() || ex.target_url.trim().is_empty() {
                return Err(RunnerError::InvalidRecordingBundle(
                    "recorded_network_exchanges entries must have non-empty method and target_url"
                        .to_string(),
                ));
            }
            let (_, _, url_secrets) = masker.mask_str(&ex.target_url);
            if url_secrets > 0 {
                return Err(RunnerError::InvalidRecordingBundle(format!(
                    "recorded_network_exchanges target_url `{}` embeds a raw credential/token",
                    ex.target_url
                )));
            }
            let decoded = BASE64_STANDARD.decode(ex.body_base64.trim()).map_err(|e| {
                RunnerError::InvalidRecordingBundle(format!(
                    "invalid base64 body in recorded_network_exchanges for `{}`: {e}",
                    ex.target_url
                ))
            })?;
            if !ex.body_sha256.is_empty() && sha256_hex(&decoded) != ex.body_sha256 {
                return Err(RunnerError::InvalidRecordingBundle(format!(
                    "body_sha256 mismatch in recorded_network_exchanges for `{}`",
                    ex.target_url
                )));
            }
            if let Ok(text) = std::str::from_utf8(&decoded) {
                let (_, _, body_secrets) = masker.mask_str(text);
                if body_secrets > 0 {
                    return Err(RunnerError::InvalidRecordingBundle(format!(
                        "recorded_network_exchanges body for `{}` embeds a raw credential/token",
                        ex.target_url
                    )));
                }
            }
        }
        Ok(())
    }

    /// Atomically writes the validated [`RecordedWorkflowBundle`] as pretty JSON to `path`.
    pub fn save_to_file(&self, path: &Path) -> Result<(), RunnerError> {
        self.validate()?;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }

        let mut payload = serde_json::to_vec_pretty(self)?;
        payload.push(b'\n');

        let seq = BUNDLE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let parent = path.parent().unwrap_or(Path::new("."));
        let tmp_path = parent.join(format!(".fw_bundle_tmp_{}_{}", std::process::id(), seq));

        let write_res = (|| -> std::io::Result<()> {
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)?;
            f.write_all(&payload)?;
            f.flush()?;
            fs::rename(&tmp_path, path)?;
            Ok(())
        })();

        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp_path);
            return Err(RunnerError::Io(err));
        }
        Ok(())
    }

    /// Loads and validates a [`RecordedWorkflowBundle`] from `path`.
    pub fn load_from_file(path: &Path) -> Result<Self, RunnerError> {
        let meta = fs::metadata(path)?;
        if meta.len() > MAX_RECORDED_BUNDLE_BYTES {
            return Err(RunnerError::InvalidRecordingBundle(format!(
                "recorded bundle `{}` exceeds {} byte limit",
                path.display(),
                MAX_RECORDED_BUNDLE_BYTES
            )));
        }
        let bytes = fs::read(path)?;
        let bundle: Self = serde_json::from_slice(&bytes)?;
        bundle.validate()?;
        Ok(bundle)
    }
}

/// Input specification for recording a deterministic workflow job run via [`record_workflow_job_run`].
#[derive(Debug, Clone)]
pub struct WorkflowRecordRequest {
    pub workflow_yaml: String,
    pub job_id: String,
    pub commit_sha: String,
    pub runtime: IsolationRuntimeSpec,
    pub inputs: BTreeMap<String, String>,
    pub env: BTreeMap<String, String>,
    pub secrets: BTreeMap<String, String>,
    pub cache_entries: BTreeMap<String, String>,
    pub workspace_dir: PathBuf,
    pub snapshot_root: PathBuf,
}

/// Parity verification report returned by [`replay_recorded_workflow_job`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowReplayVerification {
    pub recording_id: String,
    pub recorded_runtime: IsolationRuntimeKind,
    pub replay_runtime: IsolationRuntimeKind,
    pub pinned_image_digest: PinnedImageDigest,
    pub resumed_from_step: Option<usize>,
    pub replay_report: WorkflowJobRunReport,
    pub recorded_workspace_sha256: String,
    pub replay_workspace_sha256: String,
    pub step_count_matched: bool,
    pub step_outcomes_matched: bool,
    pub workspace_digest_matched: bool,
    pub slsa_subject_digest_matched: bool,
    pub deterministic_match: bool,
}

/// Partitions `raw_env` and `explicit_secrets` into `(safe_env, secret_refs)` so no secret
/// key or plaintext credential ever enters `safe_env`.
pub fn partition_env_and_secret_refs(
    raw_env: &BTreeMap<String, String>,
    explicit_secrets: &BTreeMap<String, String>,
) -> Result<(BTreeMap<String, String>, Vec<SecretReference>), RunnerError> {
    let masker = ShadowMasker::new("fw-runner-secret-ref-guard");
    let mut safe_env = BTreeMap::new();
    let mut refs_by_name: BTreeMap<String, SecretReference> = BTreeMap::new();

    for (name, val) in explicit_secrets {
        let sr = SecretReference::from_secret(name.clone(), val)?;
        refs_by_name.insert(sr.name.clone(), sr);
    }

    for (raw_key, raw_val) in raw_env {
        let key = raw_key.trim();
        if key.is_empty() || key.contains('=') || key.contains('\0') || raw_val.contains('\0') {
            return Err(RunnerError::InvalidRecordingBundle(format!(
                "invalid environment entry `{raw_key}`"
            )));
        }

        let (_, _, found_secrets) = masker.mask_str(raw_val);
        if refs_by_name.contains_key(key) || is_secret_env_key(key) || found_secrets > 0 {
            let sr = SecretReference::from_secret(key, raw_val)?;
            refs_by_name.insert(sr.name.clone(), sr);
        } else {
            safe_env.insert(key.to_string(), raw_val.clone());
        }
    }

    Ok((safe_env, refs_by_name.into_values().collect()))
}

/// Executes a workflow job with an in-process [`crate::ActionsStandinHandle`] and
/// [`RecordingHttpProxy`], hashes all secrets into [`SecretReference`]s, scrubs captured
/// network exchanges via [`ShadowMasker`], snapshots each step, optionally signs SLSA v1.0
/// provenance, and returns `(WorkflowJobRunReport, RecordedWorkflowBundle)`.
pub async fn record_workflow_job_run(
    req: &WorkflowRecordRequest,
    signer: Option<&ReceiptSigner>,
) -> Result<(WorkflowJobRunReport, RecordedWorkflowBundle), RunnerError> {
    validate_commit_sha(&req.commit_sha)?;
    req.runtime.validate()?;
    for key in req.cache_entries.keys() {
        validate_cache_entry_key(key)?;
    }

    let spec = parse_workflow_str(&req.workflow_yaml)?;
    let (safe_env, secret_refs) = partition_env_and_secret_refs(&req.env, &req.secrets)?;

    fs::create_dir_all(&req.workspace_dir)?;
    fs::create_dir_all(&req.snapshot_root)?;
    let cache_dir = materialize_cache_entries(&req.snapshot_root, &req.cache_entries)?;

    let commit_sha = req.commit_sha.trim().to_string();
    // Always use an ephemeral CSPRNG Ed25519 signing key when no explicit signer is provided;
    // never derive signing keys from public workflow metadata.
    let oidc_signer = signer.cloned().unwrap_or_else(ReceiptSigner::generate);
    let repo = safe_env
        .get("GITHUB_REPOSITORY")
        .cloned()
        .unwrap_or_else(|| format!("forgeway/{}", sanitize_repo_slug(&spec.name)));
    let git_ref = safe_env
        .get("GITHUB_REF")
        .cloned()
        .unwrap_or_else(|| "refs/heads/main".to_string());

    let standin_handle = start_actions_standin_server(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        cache_dir.clone(),
        oidc_signer,
        repo,
        git_ref,
        commit_sha.clone(),
    )
    .await?;

    let recording_proxy = RecordingHttpProxy::new(false)
        .with_passthrough_addr(standin_handle.local_addr())
        .with_allow_loopback_upstream(true);
    let proxy_handle = match recording_proxy
        .start(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
    {
        Ok(h) => h,
        Err(err) => {
            standin_handle.shutdown().await;
            return Err(err);
        }
    };

    let mut exec_env = safe_env.clone();
    inject_runtime_service_env(&mut exec_env, &standin_handle, &proxy_handle.base_url());
    let step_with = extract_step_with_maps(&req.workflow_yaml, &req.job_id);
    let trusted_loopback_urls = vec![standin_handle.base_url(), proxy_handle.base_url()];
    let standin_cache_url = standin_handle.cache_url();

    let exec_runtime = resolve_effective_exec_runtime(&req.runtime);
    let exec_res = execute_workflow_job_with_context(
        &spec,
        &req.job_id,
        &req.workspace_dir,
        &req.snapshot_root,
        &commit_sha,
        None,
        signer,
        JobExecutionOverrides {
            inputs: &req.inputs,
            safe_env: &exec_env,
            runtime: Some(&exec_runtime),
            cache_dir: Some(&cache_dir),
            cache_url: Some(&standin_cache_url),
            cache_auth_token: Some(standin_handle.runtime_token()),
            trusted_loopback_urls: &trusted_loopback_urls,
            step_with: Some(&step_with),
        },
    )
    .await;

    let raw_exchanges = recording_proxy.export_recordings();
    proxy_handle.shutdown().await;
    standin_handle.shutdown().await;

    let report = exec_res?;
    let recorded_network_exchanges = scrub_recorded_exchanges(raw_exchanges);

    let recorded_workspace_sha256 = compute_directory_manifest_sha256(&req.workspace_dir)?;
    let recorded_at_utc = now_utc_rfc3339();
    let recording_id = format!(
        "rec-{}",
        &sha256_hex(
            format!(
                "{}:{}:{}:{}:{}",
                spec.name, req.job_id, commit_sha, req.runtime.pinned_image_digest, recorded_at_utc
            )
            .as_bytes()
        )[..16]
    );

    let bundle = RecordedWorkflowBundle {
        recording_id,
        recorded_at_utc,
        workflow_yaml: req.workflow_yaml.clone(),
        job_id: req.job_id.clone(),
        commit_sha,
        runtime: req.runtime.clone(),
        executed_runtime: Some(exec_runtime.kind),
        inputs: req.inputs.clone(),
        safe_env,
        secret_refs,
        cache_entries: req.cache_entries.clone(),
        recorded_network_exchanges,
        initial_report: report.clone(),
        recorded_workspace_sha256,
    };
    bundle.validate()?;

    Ok((report, bundle))
}

/// Replays a [`RecordedWorkflowBundle`] locally inside `replay_workspace` using an in-process
/// deterministic replay stub (serving `bundle.recorded_network_exchanges` and failing closed with
/// HTTP `599` on unrecorded egress) plus a local [`crate::ActionsStandinHandle`], optionally
/// resuming from `resume_step` using `snapshot_root`, and verifies step count, step outcomes,
/// exit codes, workspace output digest, and SLSA v1.0 provenance subject parity against the
/// recorded run (including faithful reproduction of failed recorded runs).
pub async fn replay_recorded_workflow_job(
    bundle: &RecordedWorkflowBundle,
    replay_workspace: &Path,
    snapshot_root: &Path,
    resume_step: Option<usize>,
    signer: Option<&ReceiptSigner>,
) -> Result<WorkflowReplayVerification, RunnerError> {
    bundle.validate()?;
    let spec = parse_workflow_str(&bundle.workflow_yaml)?;

    fs::create_dir_all(replay_workspace)?;
    fs::create_dir_all(snapshot_root)?;
    if resume_step.is_none() {
        let stale_cache = snapshot_root.join(".recorded-cache");
        if stale_cache.exists() {
            let _ = fs::remove_dir_all(&stale_cache);
        }
    }
    let cache_dir = materialize_cache_entries(snapshot_root, &bundle.cache_entries)?;

    let oidc_signer = signer.cloned().unwrap_or_else(ReceiptSigner::generate);
    let repo = bundle
        .safe_env
        .get("GITHUB_REPOSITORY")
        .cloned()
        .unwrap_or_else(|| format!("forgeway/{}", sanitize_repo_slug(&spec.name)));
    let git_ref = bundle
        .safe_env
        .get("GITHUB_REF")
        .cloned()
        .unwrap_or_else(|| "refs/heads/main".to_string());

    let standin_handle = start_actions_standin_server(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        cache_dir.clone(),
        oidc_signer,
        repo,
        git_ref,
        bundle.commit_sha.clone(),
    )
    .await?;

    let replay_proxy =
        RecordingHttpProxy::from_recordings(bundle.recorded_network_exchanges.iter().cloned())
            .with_unrecorded_status(599)
            .with_passthrough_addr(standin_handle.local_addr());

    let proxy_handle = match replay_proxy
        .start(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
    {
        Ok(h) => h,
        Err(err) => {
            standin_handle.shutdown().await;
            return Err(err);
        }
    };

    let mut exec_env = bundle.safe_env.clone();
    inject_runtime_service_env(&mut exec_env, &standin_handle, &proxy_handle.base_url());
    let step_with = extract_step_with_maps(&bundle.workflow_yaml, &bundle.job_id);
    let trusted_loopback_urls = vec![standin_handle.base_url(), proxy_handle.base_url()];
    let standin_cache_url = standin_handle.cache_url();

    let local_kind = detect_preferred_local_runtime();
    let replay_runtime_spec = IsolationRuntimeSpec {
        kind: local_kind,
        pinned_image_digest: bundle.runtime.pinned_image_digest.clone(),
        vcpus: bundle.runtime.vcpus,
        memory_mib: bundle.runtime.memory_mib,
        network_sealed: bundle.runtime.network_sealed,
    };

    let exec_res = execute_workflow_job_with_context(
        &spec,
        &bundle.job_id,
        replay_workspace,
        snapshot_root,
        &bundle.commit_sha,
        resume_step,
        signer,
        JobExecutionOverrides {
            inputs: &bundle.inputs,
            safe_env: &exec_env,
            runtime: Some(&replay_runtime_spec),
            cache_dir: Some(&cache_dir),
            cache_url: Some(&standin_cache_url),
            cache_auth_token: Some(standin_handle.runtime_token()),
            trusted_loopback_urls: &trusted_loopback_urls,
            step_with: Some(&step_with),
        },
    )
    .await;

    proxy_handle.shutdown().await;
    standin_handle.shutdown().await;

    let replay_report = exec_res?;

    let replay_workspace_sha256 = compute_directory_manifest_sha256(replay_workspace)?;
    let expected_workspace_sha256 = if !bundle.recorded_workspace_sha256.is_empty() {
        bundle.recorded_workspace_sha256.clone()
    } else if let Some(env) = &bundle.initial_report.slsa_provenance_dsse {
        extract_slsa_subject_sha256(env)?.unwrap_or_default()
    } else {
        String::new()
    };

    let start_idx = resume_step.unwrap_or(0);
    let expected_steps = if start_idx <= bundle.initial_report.steps.len() {
        &bundle.initial_report.steps[start_idx..]
    } else {
        &[][..]
    };

    let step_count_matched = replay_report.steps.len() == expected_steps.len();
    let step_outcomes_matched = step_count_matched
        && replay_report
            .steps
            .iter()
            .zip(expected_steps.iter())
            .all(|(actual, recorded)| {
                actual.step_index == recorded.step_index
                    && actual.name == recorded.name
                    && actual.outcome == recorded.outcome
                    && actual.exit_code == recorded.exit_code
            });

    let workspace_digest_matched = !expected_workspace_sha256.is_empty()
        && replay_workspace_sha256 == expected_workspace_sha256;

    let slsa_subject_digest_matched = verify_slsa_parity(
        bundle.initial_report.slsa_provenance_dsse.as_ref(),
        replay_report.slsa_provenance_dsse.as_ref(),
        &expected_workspace_sha256,
        &replay_workspace_sha256,
        &bundle.commit_sha,
        resume_step,
        signer,
    )?;

    let deterministic_match = replay_report.passed == bundle.initial_report.passed
        && step_count_matched
        && step_outcomes_matched
        && workspace_digest_matched
        && slsa_subject_digest_matched;

    Ok(WorkflowReplayVerification {
        recording_id: bundle.recording_id.clone(),
        recorded_runtime: bundle.runtime.kind,
        replay_runtime: local_kind,
        pinned_image_digest: bundle.runtime.pinned_image_digest.clone(),
        resumed_from_step: resume_step,
        replay_report,
        recorded_workspace_sha256: expected_workspace_sha256,
        replay_workspace_sha256,
        step_count_matched,
        step_outcomes_matched,
        workspace_digest_matched,
        slsa_subject_digest_matched,
        deterministic_match,
    })
}

/// Resolves the effective local execution runtime specification for `requested`, honoring
/// host-supported backends (including live Lima VM detection for `AppleVzLima`) and falling
/// back deterministically to [`detect_preferred_local_runtime`] otherwise.
pub fn resolve_effective_exec_runtime(requested: &IsolationRuntimeSpec) -> IsolationRuntimeSpec {
    let host_supported = is_runtime_host_supported(requested.kind);

    if host_supported {
        requested.clone()
    } else {
        IsolationRuntimeSpec {
            kind: detect_preferred_local_runtime(),
            pinned_image_digest: requested.pinned_image_digest.clone(),
            vcpus: requested.vcpus,
            memory_mib: requested.memory_mib,
            network_sealed: requested.network_sealed,
        }
    }
}

fn inject_runtime_service_env(
    exec_env: &mut BTreeMap<String, String>,
    standin: &crate::standin::ActionsStandinHandle,
    proxy_url: &str,
) {
    for (k, v) in standin.actions_env() {
        exec_env.insert(k, v);
    }
    exec_env.insert("HTTP_PROXY".to_string(), proxy_url.to_string());
    exec_env.insert("http_proxy".to_string(), proxy_url.to_string());
    let standin_addr = standin.local_addr().to_string();
    exec_env.insert("NO_PROXY".to_string(), standin_addr.clone());
    exec_env.insert("no_proxy".to_string(), standin_addr);
}

fn sanitize_repo_slug(name: &str) -> String {
    let slug: String = name
        .trim()
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.') {
                (b as char).to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "workflow".to_string()
    } else {
        trimmed.to_string()
    }
}

fn scrub_recorded_exchanges(exchanges: Vec<RecordedProxyExchange>) -> Vec<RecordedProxyExchange> {
    let masker = ShadowMasker::new("fw-recorded-network-guard");
    exchanges
        .into_iter()
        .map(|mut ex| {
            let (masked_url, _, _) = masker.mask_str(&ex.target_url);
            ex.target_url = masked_url;
            if let Some(ref ct) = ex.content_type {
                let (masked_ct, _, _) = masker.mask_str(ct);
                ex.content_type = Some(masked_ct);
            }
            if let Ok(raw_bytes) = BASE64_STANDARD.decode(ex.body_base64.trim()) {
                if let Ok(text) = std::str::from_utf8(&raw_bytes) {
                    let (masked_text, pii, secrets) = masker.mask_str(text);
                    if pii > 0 || secrets > 0 {
                        let scrubbed_bytes = masked_text.as_bytes();
                        ex.body_sha256 = sha256_hex(scrubbed_bytes);
                        ex.body_base64 = BASE64_STANDARD.encode(scrubbed_bytes);
                    }
                }
            }
            ex
        })
        .collect()
}

fn extract_step_with_maps(
    workflow_yaml: &str,
    job_id: &str,
) -> BTreeMap<usize, BTreeMap<String, String>> {
    let trimmed = workflow_yaml.trim();
    if trimmed.starts_with('{') {
        if let Ok(Value::Object(root)) = serde_json::from_str::<Value>(trimmed) {
            let mut result = BTreeMap::new();
            if let Some(steps) = root
                .get("jobs")
                .and_then(Value::as_object)
                .and_then(|jobs| jobs.get(job_id))
                .and_then(Value::as_object)
                .and_then(|job| job.get("steps"))
                .and_then(Value::as_array)
            {
                for (idx, step) in steps.iter().enumerate() {
                    if let Some(with_obj) = step.get("with").and_then(Value::as_object) {
                        let mut map = BTreeMap::new();
                        for (k, v) in with_obj {
                            let val = match v {
                                Value::String(s) => s.clone(),
                                Value::Bool(b) => b.to_string(),
                                Value::Number(n) => n.to_string(),
                                Value::Null => String::new(),
                                other => other.to_string(),
                            };
                            map.insert(k.clone(), val);
                        }
                        if !map.is_empty() {
                            result.insert(idx, map);
                        }
                    }
                }
            }
            return result;
        }
    }

    extract_yaml_step_with_maps(workflow_yaml, job_id)
}

fn extract_yaml_step_with_maps(
    workflow_yaml: &str,
    target_job_id: &str,
) -> BTreeMap<usize, BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    let mut jobs_indent: Option<usize> = None;
    let mut target_job_indent: Option<usize> = None;
    let mut steps_indent: Option<usize> = None;
    let mut step_seq_indent: Option<usize> = None;
    let mut current_step_idx: Option<usize> = None;
    let mut with_indent: Option<usize> = None;

    for raw_line in workflow_yaml.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let indent = line.bytes().take_while(|&b| b == b' ').count();
        let rest = line[indent..].trim();
        if rest.is_empty() || rest.starts_with('#') || rest == "---" || rest == "..." {
            continue;
        }

        if let Some(wi) = with_indent {
            if indent > wi && !rest.starts_with("- ") {
                if let Some((k, v)) = rest.split_once(':') {
                    let key = unquote_yaml_scalar(k.trim());
                    let val = unquote_yaml_scalar(v.trim());
                    if !key.is_empty() {
                        if let Some(idx) = current_step_idx {
                            out.entry(idx)
                                .or_insert_with(BTreeMap::new)
                                .insert(key, val);
                        }
                    }
                }
                continue;
            } else {
                with_indent = None;
            }
        }

        if let Some(ji) = jobs_indent {
            if indent <= ji {
                jobs_indent = None;
                target_job_indent = None;
                steps_indent = None;
                step_seq_indent = None;
                current_step_idx = None;
            }
        }

        if jobs_indent.is_none() {
            if rest == "jobs:" {
                jobs_indent = Some(indent);
            }
            continue;
        }

        if let Some(tji) = target_job_indent {
            if indent <= tji {
                target_job_indent = None;
                steps_indent = None;
                step_seq_indent = None;
                current_step_idx = None;
            }
        }

        if target_job_indent.is_none() {
            if let Some((k, v)) = rest.split_once(':') {
                if unquote_yaml_scalar(k.trim()) == target_job_id && v.trim().is_empty() {
                    target_job_indent = Some(indent);
                }
            }
            continue;
        }

        if let Some(si) = steps_indent {
            if indent < si || (indent == si && !rest.starts_with("- ") && rest != "-") {
                steps_indent = None;
                step_seq_indent = None;
                current_step_idx = None;
            }
        }

        if steps_indent.is_none() {
            if rest == "steps:" {
                steps_indent = Some(indent);
            }
            continue;
        }

        if (rest == "-" || rest.starts_with("- "))
            && (step_seq_indent.is_none() || step_seq_indent == Some(indent))
        {
            step_seq_indent = Some(indent);
            current_step_idx = Some(match current_step_idx {
                None => 0,
                Some(prev) => prev + 1,
            });
            let after_dash = rest.strip_prefix("- ").unwrap_or("").trim();
            if after_dash == "with:" {
                with_indent = Some(indent + 2);
            }
            continue;
        }

        if current_step_idx.is_some() && rest == "with:" {
            with_indent = Some(indent);
        }
    }

    out
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed[1..trimmed.len() - 1].to_string()
    } else if trimmed.len() >= 2 && trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        trimmed[1..trimmed.len() - 1].replace("''", "'")
    } else {
        trimmed.to_string()
    }
}

fn materialize_cache_entries(
    snapshot_root: &Path,
    cache_entries: &BTreeMap<String, String>,
) -> Result<PathBuf, RunnerError> {
    let cache_dir = snapshot_root.join(".recorded-cache");
    if let Ok(meta) = fs::symlink_metadata(&cache_dir) {
        if meta.file_type().is_symlink() {
            return Err(RunnerError::InvalidRecordingBundle(format!(
                "refusing symlinked cache directory `{}`",
                cache_dir.display()
            )));
        }
    }
    fs::create_dir_all(&cache_dir)?;
    for (key, value) in cache_entries {
        validate_cache_entry_key(key)?;
        let entry_path = cache_dir.join(key);
        if let Ok(meta) = fs::symlink_metadata(&entry_path) {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(RunnerError::InvalidRecordingBundle(format!(
                    "refusing symlinked cache entry path `{}`",
                    entry_path.display()
                )));
            }
        }
        fs::write(entry_path, value.as_bytes())?;
    }
    Ok(cache_dir)
}

fn validate_cache_entry_key(key: &str) -> Result<(), RunnerError> {
    if key.is_empty()
        || key.len() > 256
        || key == "."
        || key.contains("..")
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(RunnerError::InvalidRecordingBundle(format!(
            "invalid cache entry key `{key}`"
        )));
    }
    Ok(())
}

fn validate_commit_sha(commit_sha: &str) -> Result<(), RunnerError> {
    let trimmed = commit_sha.trim();
    if trimmed.len() < 7 || trimmed.len() > 64 || !trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(RunnerError::InvalidRecordingBundle(format!(
            "commit_sha `{commit_sha}` must be an immutable 7..=64 hex commit SHA"
        )));
    }
    Ok(())
}

fn is_secret_env_key(key: &str) -> bool {
    let upper = key.trim().to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "KUBECONFIG" | "DATABASE_URL" | "REDIS_URL" | "PGPASSWORD"
    ) {
        return true;
    }
    SECRET_ENV_PREFIXES.iter().any(|p| upper.starts_with(p))
        || SECRET_ENV_SUBSTRINGS.iter().any(|s| upper.contains(s))
}

fn binary_exists_in_path(bin_name: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| dir.join(bin_name).is_file())
}

fn decode_slsa_statement(envelope: &DsseEnvelope) -> Result<SlsaInTotoStatement, RunnerError> {
    let raw = BASE64_STANDARD
        .decode(envelope.payload_base64.trim())
        .map_err(|e| RunnerError::InvalidBase64(format!("invalid SLSA payload_base64: {e}")))?;
    let stmt: SlsaInTotoStatement = serde_json::from_slice(&raw)?;
    Ok(stmt)
}

fn extract_slsa_subject_sha256(envelope: &DsseEnvelope) -> Result<Option<String>, RunnerError> {
    let stmt = decode_slsa_statement(envelope)?;
    Ok(stmt
        .subject
        .first()
        .and_then(|s| s.digest.get("sha256"))
        .cloned())
}

fn verify_slsa_parity(
    recorded_dsse: Option<&DsseEnvelope>,
    replay_dsse: Option<&DsseEnvelope>,
    expected_ws_sha256: &str,
    replay_ws_sha256: &str,
    commit_sha: &str,
    resumed_from_step: Option<usize>,
    signer: Option<&ReceiptSigner>,
) -> Result<bool, RunnerError> {
    if recorded_dsse.is_none() && replay_dsse.is_none() {
        return Ok(true);
    }

    // Cryptographically verify every present DSSE envelope with Ed25519; fail closed when
    // no trusted verifying key is supplied or signature verification fails.
    let Some(trusted_signer) = signer else {
        return Ok(false);
    };
    let pubkey_hex = trusted_signer.public_key_hex();
    if let Some(rec_env) = recorded_dsse {
        if !verify_slsa_provenance(rec_env, &pubkey_hex)? {
            return Ok(false);
        }
    }
    if let Some(rep_env) = replay_dsse {
        if !verify_slsa_provenance(rep_env, &pubkey_hex)? {
            return Ok(false);
        }
    }

    match (recorded_dsse, replay_dsse) {
        (Some(rec_env), Some(rep_env)) => {
            let rec_stmt = decode_slsa_statement(rec_env)?;
            let rep_stmt = decode_slsa_statement(rep_env)?;

            let rec_deps = &rec_stmt.predicate.build_definition.resolved_dependencies;
            let rep_deps = &rep_stmt.predicate.build_definition.resolved_dependencies;
            let deps_match = rec_deps.len() == rep_deps.len()
                && rec_deps
                    .iter()
                    .zip(rep_deps.iter())
                    .enumerate()
                    .all(|(idx, (a, b))| {
                        if a.name != b.name {
                            return false;
                        }
                        if idx == 0 && resumed_from_step.is_some() {
                            // When resuming mid-job from step k > 0, the pre-execution workspace
                            // input digest reflects the restored step-(k-1) snapshot rather than the
                            // initial step-0 workspace; still require gitCommit parity.
                            a.digest.get("gitCommit") == b.digest.get("gitCommit")
                                && b.digest.get("sha256").is_some_and(|s| !s.is_empty())
                        } else {
                            a.digest == b.digest
                        }
                    });

            let subjects_match = rec_stmt.predicate_type == SLSA_PROVENANCE_V1_TYPE
                && rep_stmt.predicate_type == SLSA_PROVENANCE_V1_TYPE
                && rec_stmt.subject.len() == rep_stmt.subject.len()
                && rec_stmt
                    .subject
                    .iter()
                    .zip(rep_stmt.subject.iter())
                    .all(|(a, b)| a.name == b.name && a.digest == b.digest)
                && rec_stmt.predicate.build_definition.build_type
                    == rep_stmt.predicate.build_definition.build_type
                && deps_match;

            Ok(subjects_match)
        }
        (None, Some(rep_env)) => {
            let rep_stmt = decode_slsa_statement(rep_env)?;
            Ok(rep_stmt.predicate_type == SLSA_PROVENANCE_V1_TYPE
                && rep_stmt.subject.first().is_some_and(|s| {
                    s.digest.get("sha256").map(String::as_str) == Some(replay_ws_sha256)
                        && s.digest.get("gitCommit").map(String::as_str) == Some(commit_sha)
                }))
        }
        (Some(rec_env), None) => {
            let rec_stmt = decode_slsa_statement(rec_env)?;
            Ok(rec_stmt.predicate_type == SLSA_PROVENANCE_V1_TYPE
                && rec_stmt.subject.first().is_some_and(|s| {
                    s.digest.get("sha256").map(String::as_str) == Some(expected_ws_sha256)
                        && s.digest.get("gitCommit").map(String::as_str) == Some(commit_sha)
                }))
        }
        (None, None) => Ok(true),
    }
}
