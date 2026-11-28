//! Recorded workflow bundle, isolation runtime driver, secret-reference redactor,
//! and local/cloud deterministic replay verifier (`product-plan.md §3.5, §7 Slice 3`).

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use mf_fork::ShadowMasker;
use mf_gate::ReceiptSigner;
use mf_protocol::{now_utc_rfc3339, sha256_hex, DsseEnvelope, WorkflowJobRunReport};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::executor::{execute_workflow_job_with_context, JobExecutionOverrides};
use crate::slsa::{
    compute_directory_manifest_sha256, SlsaInTotoStatement, SLSA_PROVENANCE_V1_TYPE,
};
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
/// laptop, customer cluster, and cloud runners (`product-plan.md §3.5`).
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

/// Detects the preferred local isolation runtime available on the current host.
pub fn detect_preferred_local_runtime() -> IsolationRuntimeKind {
    if cfg!(target_os = "macos") {
        if Path::new("/usr/bin/sandbox-exec").exists() {
            IsolationRuntimeKind::MacosSeatbelt
        } else if binary_exists_in_path("limactl") {
            IsolationRuntimeKind::AppleVzLima
        } else {
            IsolationRuntimeKind::HostCow
        }
    } else if cfg!(target_os = "linux") {
        if binary_exists_in_path("cloud-hypervisor") && Path::new("/dev/kvm").exists() {
            IsolationRuntimeKind::CloudHypervisor
        } else if binary_exists_in_path("crun") {
            IsolationRuntimeKind::CrunContainer
        } else {
            IsolationRuntimeKind::HostCow
        }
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

/// Portable, secret-free recording of a workflow job run (`product-plan.md §3.5`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordedWorkflowBundle {
    pub recording_id: String,
    pub recorded_at_utc: String,
    pub workflow_yaml: String,
    pub job_id: String,
    pub commit_sha: String,
    pub runtime: IsolationRuntimeSpec,
    #[serde(default)]
    pub inputs: BTreeMap<String, String>,
    #[serde(default)]
    pub safe_env: BTreeMap<String, String>,
    #[serde(default)]
    pub secret_refs: Vec<SecretReference>,
    #[serde(default)]
    pub cache_entries: BTreeMap<String, String>,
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

        let masker = ShadowMasker::new("mf-recorded-bundle-guard");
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
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let tmp_path = parent.join(format!(".mf_bundle_tmp_{}_{}", std::process::id(), seq));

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
    let masker = ShadowMasker::new("mf-runner-secret-ref-guard");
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

/// Executes a workflow job, hashes all secrets into [`SecretReference`]s, snapshots each step,
/// optionally signs SLSA v1.0 provenance, and returns `(WorkflowJobRunReport, RecordedWorkflowBundle)`.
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

    let exec_runtime = resolve_effective_exec_runtime(&req.runtime);
    let report = execute_workflow_job_with_context(
        &spec,
        &req.job_id,
        &req.workspace_dir,
        &req.snapshot_root,
        req.commit_sha.trim(),
        None,
        signer,
        JobExecutionOverrides {
            inputs: &req.inputs,
            safe_env: &safe_env,
            runtime: Some(&exec_runtime),
            cache_dir: Some(&cache_dir),
        },
    )
    .await?;

    let recorded_workspace_sha256 = compute_directory_manifest_sha256(&req.workspace_dir)?;
    let recorded_at_utc = now_utc_rfc3339();
    let recording_id = format!(
        "rec-{}",
        &sha256_hex(
            format!(
                "{}:{}:{}:{}:{}",
                spec.name,
                req.job_id,
                req.commit_sha.trim(),
                req.runtime.pinned_image_digest,
                recorded_at_utc
            )
            .as_bytes()
        )[..16]
    );

    let bundle = RecordedWorkflowBundle {
        recording_id,
        recorded_at_utc,
        workflow_yaml: req.workflow_yaml.clone(),
        job_id: req.job_id.clone(),
        commit_sha: req.commit_sha.trim().to_string(),
        runtime: req.runtime.clone(),
        inputs: req.inputs.clone(),
        safe_env,
        secret_refs,
        cache_entries: req.cache_entries.clone(),
        initial_report: report.clone(),
        recorded_workspace_sha256,
    };
    bundle.validate()?;

    Ok((report, bundle))
}

/// Replays a [`RecordedWorkflowBundle`] locally inside `replay_workspace` (optionally resuming
/// from `resume_step` using `snapshot_root`) and verifies step count, step outcomes, workspace
/// output digest, and SLSA v1.0 provenance subject parity against the recorded run.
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
    let cache_dir = materialize_cache_entries(snapshot_root, &bundle.cache_entries)?;

    let local_kind = detect_preferred_local_runtime();
    let replay_runtime_spec = IsolationRuntimeSpec {
        kind: local_kind,
        pinned_image_digest: bundle.runtime.pinned_image_digest.clone(),
        vcpus: bundle.runtime.vcpus,
        memory_mib: bundle.runtime.memory_mib,
        network_sealed: bundle.runtime.network_sealed,
    };

    let replay_report = execute_workflow_job_with_context(
        &spec,
        &bundle.job_id,
        replay_workspace,
        snapshot_root,
        &bundle.commit_sha,
        resume_step,
        signer,
        JobExecutionOverrides {
            inputs: &bundle.inputs,
            safe_env: &bundle.safe_env,
            runtime: Some(&replay_runtime_spec),
            cache_dir: Some(&cache_dir),
        },
    )
    .await?;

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

fn resolve_effective_exec_runtime(requested: &IsolationRuntimeSpec) -> IsolationRuntimeSpec {
    let host_supported = match requested.kind {
        IsolationRuntimeKind::MacosSeatbelt => {
            cfg!(target_os = "macos") && Path::new("/usr/bin/sandbox-exec").exists()
        }
        IsolationRuntimeKind::HostCow => true,
        IsolationRuntimeKind::AppleVzLima
        | IsolationRuntimeKind::CloudHypervisor
        | IsolationRuntimeKind::CrunContainer => false,
    };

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

fn materialize_cache_entries(
    snapshot_root: &Path,
    cache_entries: &BTreeMap<String, String>,
) -> Result<PathBuf, RunnerError> {
    let cache_dir = snapshot_root.join(".recorded-cache");
    fs::create_dir_all(&cache_dir)?;
    for (key, value) in cache_entries {
        validate_cache_entry_key(key)?;
        fs::write(cache_dir.join(key), value.as_bytes())?;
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
) -> Result<bool, RunnerError> {
    match (recorded_dsse, replay_dsse) {
        (Some(rec_env), Some(rep_env)) => {
            let rec_stmt = decode_slsa_statement(rec_env)?;
            let rep_stmt = decode_slsa_statement(rep_env)?;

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
                && rec_stmt
                    .predicate
                    .build_definition
                    .resolved_dependencies
                    .len()
                    == rep_stmt
                        .predicate
                        .build_definition
                        .resolved_dependencies
                        .len()
                && rec_stmt
                    .predicate
                    .build_definition
                    .resolved_dependencies
                    .iter()
                    .zip(
                        rep_stmt
                            .predicate
                            .build_definition
                            .resolved_dependencies
                            .iter(),
                    )
                    .all(|(a, b)| a.name == b.name && a.digest == b.digest);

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
