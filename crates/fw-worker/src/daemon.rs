//! Cryptographically verified VPC Cluster Agent daemon (`ClusterAgentWorker`).
//!
//! Claims `SignedJobEnvelope`s over outbound HTTP/1.1, enforces pinned Ed25519
//! control-plane signature verification **before** inspecting or executing job
//! payloads, orchestrates ephemeral CoW forks, live Tri-Fork replay, IaC blast-radius
//! scoring, asymmetric gate evaluation, and DSSE receipt signing, and tears down
//! temporary forks on completion.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fw_control::verify_job_envelope;
use fw_forge_mcp::StateStore;
use fw_fork::ForkManager;
use fw_gate::{evaluate_gate, score_plan_json, sign_receipt, ReceiptSigner};
use fw_incident::{reproduce_and_prove_incident, IncidentReproRequest, IncidentStore};
use fw_protocol::{
    now_utc_rfc3339, sha256_hex, ControlJob, ForgewayConfig, ForkHandle, ForkSpec,
    GoldenSnapshotEntry, IncidentReproStatus, JobKind, ProofBundleInput, ProofRunSummary,
    ReplayCorpus, WorkerExecutionOutcome,
};
use fw_replay::run_trifork_proof_live;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::watch;

use crate::client::{host_is_loopback, ControlPlaneClient};
use crate::WorkerError;

static FORK_NONCE: AtomicU64 = AtomicU64::new(1);
const MAX_TRACKED_LEASES: usize = 4_096;
const MAX_DAEMON_BACKOFF: Duration = Duration::from_secs(30);

/// Runtime configuration for [`ClusterAgentWorker`].
#[derive(Clone, Serialize, Deserialize)]
pub struct WorkerConfig {
    pub worker_id: String,
    pub control_plane_origin: String,
    pub agent_bearer_token: String,
    pub pinned_control_plane_pubkey_hex: String,
    pub work_root: PathBuf,
    pub forgeway_config: ForgewayConfig,
}

impl std::fmt::Debug for WorkerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerConfig")
            .field("worker_id", &self.worker_id)
            .field("control_plane_origin", &self.control_plane_origin)
            .field("agent_bearer_token", &"[REDACTED]")
            .field(
                "pinned_control_plane_pubkey_hex",
                &self.pinned_control_plane_pubkey_hex,
            )
            .field("work_root", &self.work_root)
            .field("project", &self.forgeway_config.project.name)
            .finish()
    }
}

impl WorkerConfig {
    /// Attaches a custom PEM root certificate (or CA bundle) for outbound `https://`
    /// connections to a self-hosted or VPC-private `ControlPlaneServer` while preserving
    /// 100% struct-literal compatibility on [`WorkerConfig`].
    pub fn with_root_certificate_pem(self, cert_pem: &[u8]) -> WorkerConfigWithTls {
        WorkerConfigWithTls {
            config: self,
            root_certs_pem: vec![cert_pem.to_vec()],
        }
    }
}

/// [`WorkerConfig`] paired with one or more custom `rustls` root CA certificates.
#[derive(Clone, Debug)]
pub struct WorkerConfigWithTls {
    pub config: WorkerConfig,
    pub root_certs_pem: Vec<Vec<u8>>,
}

impl WorkerConfigWithTls {
    /// Appends an additional PEM-encoded root CA certificate.
    pub fn with_root_certificate_pem(mut self, cert_pem: &[u8]) -> Self {
        self.root_certs_pem.push(cert_pem.to_vec());
        self
    }
}

impl From<WorkerConfig> for WorkerConfigWithTls {
    fn from(config: WorkerConfig) -> Self {
        Self {
            config,
            root_certs_pem: Vec::new(),
        }
    }
}

impl std::ops::Deref for WorkerConfigWithTls {
    type Target = WorkerConfig;

    fn deref(&self) -> &Self::Target {
        &self.config
    }
}

/// Optional execution inputs embedded inside `ControlJob.payload_json`.
///
/// All fields default to `None` so raw GitHub App webhook payloads (`pull_request`,
/// `merge_group`) deserialize cleanly alongside rich live-proof job payloads.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExecutableJobPayload {
    #[serde(default)]
    pub golden_source_dir: Option<String>,
    #[serde(default)]
    pub corpus: Option<ReplayCorpus>,
    #[serde(default)]
    pub base_a_origin: Option<String>,
    #[serde(default)]
    pub base_b_origin: Option<String>,
    #[serde(default)]
    pub candidate_origin: Option<String>,
    #[serde(default)]
    pub iac_plan_json: Option<String>,
    #[serde(default)]
    pub triggering_actor: Option<String>,
    #[serde(default)]
    pub approving_actor: Option<String>,
}

#[derive(Default)]
struct ExecutedLeaseTracker {
    set: HashSet<(String, u32)>,
    order: VecDeque<(String, u32)>,
}

impl ExecutedLeaseTracker {
    fn check_and_record(&mut self, job_id: &str, attempts: u32) -> bool {
        let key = (job_id.to_string(), attempts);
        if self.set.contains(&key) {
            return false;
        }
        while self.set.len() >= MAX_TRACKED_LEASES {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            } else {
                break;
            }
        }
        self.set.insert(key.clone());
        self.order.push_back(key);
        true
    }
}

/// Outbound-only VPC cluster worker daemon verifying Ed25519 job envelopes and
/// executing isolated multi-fork proofs.
pub struct ClusterAgentWorker {
    cfg: WorkerConfig,
    client: ControlPlaneClient,
    signer: ReceiptSigner,
    state_store: Arc<StateStore>,
    incident_store: Arc<IncidentStore>,
    fork_manager: ForkManager,
    forks_root: PathBuf,
    allowed_golden_roots: Vec<PathBuf>,
    allowed_replay_hosts: Vec<String>,
    executed_leases: Mutex<ExecutedLeaseTracker>,
}

impl std::fmt::Debug for ClusterAgentWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClusterAgentWorker")
            .field("cfg", &self.cfg)
            .field("receipt_public_key_hex", &self.signer.public_key_hex())
            .finish_non_exhaustive()
    }
}

impl ClusterAgentWorker {
    /// Initializes a [`ClusterAgentWorker`] pinned to `cfg.pinned_control_plane_pubkey_hex`,
    /// preparing `<work_root>/forks` for isolated CoW execution.
    pub fn new(
        cfg: impl Into<WorkerConfigWithTls>,
        signer: ReceiptSigner,
        state_store: Arc<StateStore>,
    ) -> Result<Self, WorkerError> {
        let tls_cfg: WorkerConfigWithTls = cfg.into();
        let cfg = tls_cfg.config;
        if cfg.worker_id.trim().is_empty() {
            return Err(WorkerError::InvalidConfig(
                "worker_id must not be empty".to_string(),
            ));
        }

        validate_ed25519_pubkey_hex(&cfg.pinned_control_plane_pubkey_hex)?;

        let mut client =
            ControlPlaneClient::new(&cfg.control_plane_origin, &cfg.agent_bearer_token)?;
        for cert_pem in &tls_cfg.root_certs_pem {
            client = client.with_root_certificate_pem(cert_pem)?;
        }
        let forks_root = cfg.work_root.join("forks");
        fs::create_dir_all(&forks_root)?;
        let fork_manager = ForkManager::new(cfg.work_root.join("fork-meta"))?;
        let incident_store = Arc::new(IncidentStore::open(cfg.work_root.join("incidents.db"))?);

        let mut allowed_golden_roots = vec![cfg.work_root.clone()];
        if let Some(ref configured_golden) = cfg.forgeway_config.fork.golden_parent_path {
            if !configured_golden.trim().is_empty() {
                allowed_golden_roots.push(PathBuf::from(configured_golden.trim()));
            }
        }

        Ok(Self {
            cfg,
            client,
            signer,
            state_store,
            incident_store,
            fork_manager,
            forks_root,
            allowed_golden_roots,
            allowed_replay_hosts: Vec::new(),
            executed_leases: Mutex::new(ExecutedLeaseTracker::default()),
        })
    }

    /// Replaces the worker's persistent [`IncidentStore`] (for example, to share the
    /// repository's `.forgeway/incidents.db` golden snapshot catalog).
    pub fn with_incident_store(mut self, store: Arc<IncidentStore>) -> Self {
        self.incident_store = store;
        self
    }

    /// Returns a reference to the worker's persistent [`IncidentStore`].
    pub fn incident_store(&self) -> &IncidentStore {
        &self.incident_store
    }

    /// Adds an allowlisted directory root from which job `golden_source_dir` paths may be forked.
    pub fn with_allowed_golden_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.allowed_golden_roots.push(root.into());
        self
    }

    /// Adds an explicitly allowlisted hostname or IP permitted as a live replay target origin
    /// (in addition to loopback addresses, which are always allowed).
    pub fn with_allowed_replay_host(mut self, host: impl Into<String>) -> Self {
        let clean = host
            .into()
            .trim()
            .trim_matches(|c| c == '[' || c == ']')
            .to_ascii_lowercase();
        if !clean.is_empty() {
            self.allowed_replay_hosts.push(clean);
        }
        self
    }

    /// Attaches an additional PEM-encoded root CA certificate to this worker's
    /// outbound [`ControlPlaneClient`].
    pub fn with_root_certificate_pem(mut self, cert_pem: &[u8]) -> Result<Self, WorkerError> {
        self.client = self.client.with_root_certificate_pem(cert_pem)?;
        Ok(self)
    }

    /// Borrows the worker's [`WorkerConfig`].
    pub fn config(&self) -> &WorkerConfig {
        &self.cfg
    }

    /// Borrows the outbound [`ControlPlaneClient`].
    pub fn client(&self) -> &ControlPlaneClient {
        &self.client
    }

    /// Borrows the worker's Ed25519 DSSE [`ReceiptSigner`].
    pub fn signer(&self) -> &ReceiptSigner {
        &self.signer
    }

    /// Returns the hex-encoded Ed25519 verifying key for DSSE receipts signed by this worker.
    pub fn receipt_public_key_hex(&self) -> String {
        self.signer.public_key_hex()
    }

    /// Borrows the [`StateStore`] where proof runs and signed DSSE receipts are persisted.
    pub fn state_store(&self) -> &Arc<StateStore> {
        &self.state_store
    }

    /// Borrows the worker's [`ForkManager`].
    pub fn fork_manager(&self) -> &ForkManager {
        &self.fork_manager
    }

    /// Polls the control plane once, verifies the Ed25519 envelope signature against the
    /// pinned public key, and executes the proof job when authentic.
    pub async fn poll_and_execute_once(
        &self,
    ) -> Result<Option<WorkerExecutionOutcome>, WorkerError> {
        let Some(envelope) = self.client.claim_signed_job(&self.cfg.worker_id).await? else {
            return Ok(None);
        };

        // CRITICAL SECURITY CHECK: Verify Ed25519 signature over canonical ControlJob + key_id
        // + issued_at_utc BEFORE parsing payload_json, touching disk forks, or executing proofs.
        let verified = verify_job_envelope(&envelope, &self.cfg.pinned_control_plane_pubkey_hex)?;
        if !verified {
            return Ok(Some(WorkerExecutionOutcome {
                job_id: envelope.job.job_id,
                worker_id: self.cfg.worker_id.clone(),
                envelope_verified: false,
                succeeded: false,
                decision: None,
                receipt_id: None,
                detail: format!(
                    "rejected untrusted SignedJobEnvelope (key_id `{}`): Ed25519 signature verification failed against pinned control-plane public key",
                    envelope.key_id
                ),
            }));
        }

        // Verify lease binding: the signed envelope MUST be addressed to this exact worker_id.
        if envelope.job.worker_id.as_deref() != Some(self.cfg.worker_id.as_str()) {
            return Ok(Some(WorkerExecutionOutcome {
                job_id: envelope.job.job_id,
                worker_id: self.cfg.worker_id.clone(),
                envelope_verified: false,
                succeeded: false,
                decision: None,
                receipt_id: None,
                detail: format!(
                    "rejected SignedJobEnvelope: job.worker_id ({:?}) does not match worker `{}`",
                    envelope.job.worker_id, self.cfg.worker_id
                ),
            }));
        }

        // Prevent replay of already-executed `(job_id, attempts)` leases.
        {
            let mut tracker = match self.executed_leases.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            if !tracker.check_and_record(&envelope.job.job_id, envelope.job.attempts) {
                return Ok(Some(WorkerExecutionOutcome {
                    job_id: envelope.job.job_id.clone(),
                    worker_id: self.cfg.worker_id.clone(),
                    envelope_verified: false,
                    succeeded: false,
                    decision: None,
                    receipt_id: None,
                    detail: format!(
                        "rejected replayed SignedJobEnvelope for `(job_id={}, attempts={})`",
                        envelope.job.job_id, envelope.job.attempts
                    ),
                }));
            }
        }

        let job = envelope.job;
        let raw_value: Value = if job.payload_json.trim().is_empty() {
            Value::Object(Map::new())
        } else {
            serde_json::from_str(&job.payload_json)?
        };

        if job.kind == JobKind::IncidentRepro
            && raw_value.get("alert").is_some()
            && raw_value.get("broken_origin").is_some()
        {
            return self.execute_incident_repro_job(&job, raw_value).await;
        }

        let payload: ExecutableJobPayload = serde_json::from_value(raw_value.clone())?;
        let mut created_fork_ids: Vec<String> = Vec::new();

        let execution_result = async {
            // 1. Optional CoW fork creation under `<work_root>/forks`
            if let Some(source_dir) = payload
                .golden_source_dir
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let confined_source = self.validate_golden_source_dir(source_dir)?;
                let has_trifork_targets = payload.corpus.is_some()
                    && non_empty_opt(payload.base_a_origin.as_deref()).is_some()
                    && non_empty_opt(payload.base_b_origin.as_deref()).is_some()
                    && non_empty_opt(payload.candidate_origin.as_deref()).is_some();

                let lanes: &[&str] = if has_trifork_targets {
                    &["base-a", "base-b", "candidate"]
                } else {
                    &["candidate"]
                };

                let handles = self
                    .create_ephemeral_forks(
                        &job.job_id,
                        &confined_source.to_string_lossy(),
                        lanes,
                    )
                    .await?;
                for handle in handles {
                    created_fork_ids.push(handle.fork_id);
                }
            }

            // 2. Optional live Tri-Fork L7 HTTP differential proof
            let tri_fork_report = if let (
                Some(ref corpus),
                Some(base_a),
                Some(base_b),
                Some(candidate),
            ) = (
                &payload.corpus,
                non_empty_opt(payload.base_a_origin.as_deref()),
                non_empty_opt(payload.base_b_origin.as_deref()),
                non_empty_opt(payload.candidate_origin.as_deref()),
            ) {
                self.validate_replay_origin(base_a)?;
                self.validate_replay_origin(base_b)?;
                self.validate_replay_origin(candidate)?;
                Some(
                    run_trifork_proof_live(
                        corpus,
                        base_a,
                        base_b,
                        candidate,
                        &self.cfg.forgeway_config.replay,
                        None,
                    )
                    .await?,
                )
            } else {
                None
            };

            // 3. Optional OpenTofu / Terraform plan.json blast-radius scoring
            let iac_report = if let Some(raw_plan) = non_empty_opt(payload.iac_plan_json.as_deref())
            {
                Some(score_plan_json(raw_plan, None)?)
            } else {
                None
            };

            // 4. Asymmetric gate evaluation + Ed25519 DSSE attestation
            let base_commit = extract_base_commit(
                &raw_value,
                &self.cfg.forgeway_config.project.default_branch,
            );
            let triggering_actor = payload
                .triggering_actor
                .as_deref()
                .and_then(|s| non_empty_opt(Some(s)))
                .map(str::to_owned)
                .or_else(|| extract_webhook_actor(&raw_value))
                .unwrap_or_else(|| "fw-worker".to_string());
            let approving_actor = payload
                .approving_actor
                .as_deref()
                .and_then(|s| non_empty_opt(Some(s)))
                .map(str::to_owned);
            let change_category = raw_value
                .get("change_category")
                .and_then(Value::as_str)
                .and_then(|s| non_empty_opt(Some(s)))
                .map(str::to_owned);
            let environment = raw_value
                .get("environment")
                .and_then(Value::as_str)
                .and_then(|s| non_empty_opt(Some(s)))
                .map(str::to_owned);

            let bundle = ProofBundleInput {
                repo: job.repo.clone(),
                pr_number: job.pr_number,
                base_commit,
                candidate_commit: job.commit_sha.clone(),
                change_category,
                environment,
                triggering_actor,
                approving_actor,
                tri_fork: tri_fork_report,
                browser: None,
                iac: iac_report,
                sql_lint: None,
                external_signals: Vec::new(),
            };

            let decision = evaluate_gate(&self.cfg.forgeway_config, &bundle);
            let receipt = sign_receipt(&self.signer, &bundle, decision.clone())?;

            let proof_run = self
                .persist_run_and_receipt(&job, &decision, &receipt)
                .await?;

            let fork_count = created_fork_ids.len();
            let result_summary = serde_json::json!({
                "job_id": job.job_id,
                "worker_id": self.cfg.worker_id,
                "kind": job.kind,
                "repo": job.repo,
                "pr_number": job.pr_number,
                "commit_sha": job.commit_sha,
                "run_id": proof_run.run_id,
                "receipt_id": receipt.receipt_id,
                "forks_created": fork_count,
                "decision": decision,
                "proof_run": proof_run,
                "receipt": receipt,
            });

            let completed = self
                .client
                .complete_job_with_result(&job.job_id, &self.cfg.worker_id, Some(result_summary))
                .await?;

            let detail = format!(
                "verified {:?} job `{}` (forks_created_and_cleaned={}, action={:?}, risk={:?}, receipt=`{}`, completed={})",
                job.kind,
                job.job_id,
                fork_count,
                decision.action,
                decision.computed_risk,
                receipt.receipt_id,
                completed
            );

            Ok::<WorkerExecutionOutcome, WorkerError>(WorkerExecutionOutcome {
                job_id: job.job_id.clone(),
                worker_id: self.cfg.worker_id.clone(),
                envelope_verified: true,
                succeeded: completed,
                decision: Some(decision),
                receipt_id: Some(receipt.receipt_id),
                detail,
            })
        }
        .await;

        self.cleanup_ephemeral_forks(&created_fork_ids).await;

        execution_result.map(Some)
    }

    /// Runs the outbound poll-and-execute loop until `shutdown` signals `true` (or closes),
    /// surviving transient poll/execution errors with bounded exponential backoff and returning
    /// the total number of claimed job envelopes processed.
    pub async fn run_daemon_loop(
        &self,
        poll_interval: Duration,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<usize, WorkerError> {
        let effective_interval = poll_interval.max(Duration::from_millis(1));
        let mut processed = 0usize;
        let mut consecutive_errors = 0u32;

        loop {
            if *shutdown.borrow() {
                break;
            }

            match self.poll_and_execute_once().await {
                Ok(Some(_outcome)) => {
                    consecutive_errors = 0;
                    processed += 1;
                    tokio::task::yield_now().await;
                }
                Ok(None) => {
                    consecutive_errors = 0;
                    tokio::select! {
                        _ = tokio::time::sleep(effective_interval) => {}
                        changed = shutdown.changed() => {
                            if changed.is_err() || *shutdown.borrow() {
                                break;
                            }
                        }
                    }
                }
                Err(err) => {
                    consecutive_errors = consecutive_errors.saturating_add(1);
                    eprintln!(
                        "fw-worker `{}`: transient poll/job error (attempt {}): {err}",
                        self.cfg.worker_id, consecutive_errors
                    );
                    let shift = consecutive_errors.min(5);
                    let factor = 1u32 << shift;
                    let backoff = effective_interval
                        .saturating_mul(factor)
                        .min(MAX_DAEMON_BACKOFF);
                    tokio::select! {
                        _ = tokio::time::sleep(backoff) => {}
                        changed = shutdown.changed() => {
                            if changed.is_err() || *shutdown.borrow() {
                                break;
                            }
                        }
                    }
                }
            }
        }

        Ok(processed)
    }

    fn validate_golden_source_dir(&self, raw_dir: &str) -> Result<PathBuf, WorkerError> {
        let requested = Path::new(raw_dir);
        let canon_requested = fs::canonicalize(requested).map_err(|e| {
            WorkerError::InvalidConfig(format!(
                "golden_source_dir `{raw_dir}` cannot be resolved: {e}"
            ))
        })?;
        if !canon_requested.is_dir() {
            return Err(WorkerError::InvalidConfig(format!(
                "golden_source_dir `{raw_dir}` is not a directory"
            )));
        }

        let allowed = self.allowed_golden_roots.iter().any(|root| {
            fs::canonicalize(root)
                .map(|canon_root| canon_requested.starts_with(&canon_root))
                .unwrap_or(false)
        });
        if !allowed {
            return Err(WorkerError::InvalidConfig(format!(
                "golden_source_dir `{raw_dir}` is outside worker allowlisted roots"
            )));
        }
        Ok(canon_requested)
    }

    fn validate_replay_origin(&self, raw_origin: &str) -> Result<(), WorkerError> {
        let trimmed = raw_origin.trim();
        let parsed = reqwest::Url::parse(trimmed).map_err(|e| WorkerError::InvalidUri {
            uri: raw_origin.to_string(),
            reason: format!("invalid replay target origin: {e}"),
        })?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(WorkerError::InvalidUri {
                uri: raw_origin.to_string(),
                reason: format!("unsupported replay target scheme `{}`", parsed.scheme()),
            });
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(WorkerError::InvalidUri {
                uri: raw_origin.to_string(),
                reason: "replay target origin must not contain credentials".to_string(),
            });
        }
        let host = parsed.host_str().ok_or_else(|| WorkerError::InvalidUri {
            uri: raw_origin.to_string(),
            reason: "replay target origin missing host".to_string(),
        })?;
        let clean_host = host.trim_matches(|c| c == '[' || c == ']');
        let lower_host = clean_host.to_ascii_lowercase();

        if host_is_loopback(clean_host) {
            return Ok(());
        }
        if self.allowed_replay_hosts.iter().any(|h| h == &lower_host) {
            return Ok(());
        }
        if let Ok(ip) = clean_host.parse::<IpAddr>() {
            return Err(WorkerError::InvalidUri {
                uri: raw_origin.to_string(),
                reason: format!(
                    "replay target IP `{ip}` is not loopback or explicitly allowlisted"
                ),
            });
        }
        Err(WorkerError::InvalidUri {
            uri: raw_origin.to_string(),
            reason: format!(
                "replay target host `{clean_host}` is not loopback or explicitly allowlisted"
            ),
        })
    }

    async fn execute_incident_repro_job(
        &self,
        job: &ControlJob,
        raw_value: Value,
    ) -> Result<Option<WorkerExecutionOutcome>, WorkerError> {
        let mut req: IncidentReproRequest = serde_json::from_value(raw_value.clone())?;
        self.validate_replay_origin(&req.broken_origin)?;
        if let Some(ref fix_origin) = req.candidate_fix_origin {
            self.validate_replay_origin(fix_origin)?;
        }
        req.fork_target_root = self.forks_root.clone();
        if req.repo.trim().is_empty() {
            req.repo = job.repo.clone();
        }

        // Validate ALL pre-incident snapshots supplied inside the signed job envelope before
        // registering any of them, so a rejected payload never mutates `incident_store` partially.
        if let Some(snaps_val) = raw_value.get("snapshots").filter(|v| !v.is_null()) {
            let supplied_snapshots: Vec<GoldenSnapshotEntry> =
                serde_json::from_value(snaps_val.clone())?;
            let mut validated_snapshots = Vec::with_capacity(supplied_snapshots.len());
            for mut snap in supplied_snapshots {
                let confined = self.validate_golden_source_dir(&snap.path)?;
                snap.path = confined.to_string_lossy().into_owned();
                validated_snapshots.push(snap);
            }
            for snap in &validated_snapshots {
                self.incident_store.register_snapshot(snap)?;
            }
        }

        let (report, maybe_receipt) = reproduce_and_prove_incident(
            &self.fork_manager,
            &self.incident_store,
            &self.signer,
            &self.cfg.forgeway_config,
            req,
        )
        .await?;

        if let Some(ref fork_id) = report.repro_fork_id {
            self.cleanup_ephemeral_forks(std::slice::from_ref(fork_id))
                .await;
        }

        let (decision, receipt) = match maybe_receipt {
            Some(rcpt) => (rcpt.decision.clone(), rcpt),
            None => {
                let bundle = ProofBundleInput {
                    repo: job.repo.clone(),
                    pr_number: job.pr_number,
                    base_commit: self.cfg.forgeway_config.project.default_branch.clone(),
                    candidate_commit: job.commit_sha.clone(),
                    change_category: Some("incident_repro".to_string()),
                    environment: None,
                    triggering_actor: "fw-worker".to_string(),
                    approving_actor: None,
                    tri_fork: None,
                    browser: None,
                    iac: None,
                    sql_lint: None,
                    external_signals: Vec::new(),
                };
                let mut dec = evaluate_gate(&self.cfg.forgeway_config, &bundle);
                dec.checks_passed = report.status == IncidentReproStatus::FixProven;
                let rcpt = sign_receipt(&self.signer, &bundle, dec.clone())?;
                (dec, rcpt)
            }
        };

        let proof_run = self
            .persist_run_and_receipt(job, &decision, &receipt)
            .await?;
        let result_summary = serde_json::json!({
            "job_id": job.job_id,
            "worker_id": self.cfg.worker_id,
            "kind": job.kind,
            "repo": job.repo,
            "pr_number": job.pr_number,
            "commit_sha": job.commit_sha,
            "run_id": proof_run.run_id,
            "receipt_id": receipt.receipt_id,
            "incident_id": report.incident_id,
            "incident_status": report.status,
            "decision": decision,
            "proof_run": proof_run,
            "receipt": receipt,
            "incident": report,
        });
        let completed = self
            .client
            .complete_job_with_result(&job.job_id, &self.cfg.worker_id, Some(result_summary))
            .await?;

        Ok(Some(WorkerExecutionOutcome {
            job_id: job.job_id.clone(),
            worker_id: self.cfg.worker_id.clone(),
            envelope_verified: true,
            succeeded: completed,
            decision: Some(decision),
            receipt_id: Some(receipt.receipt_id.clone()),
            detail: format!(
                "incident `{}` processed with status {:?} (receipt=`{}`)",
                report.incident_id, report.status, receipt.receipt_id
            ),
        }))
    }

    async fn create_ephemeral_forks(
        &self,
        job_id: &str,
        source_dir: &str,
        lanes: &[&str],
    ) -> Result<Vec<ForkHandle>, WorkerError> {
        let fork_mgr = self.fork_manager.clone();
        let store = Arc::clone(&self.state_store);
        let target_root = self.forks_root.to_string_lossy().into_owned();
        let backend = self.cfg.forgeway_config.fork.backend;
        let mask_pii = self.cfg.forgeway_config.fork.mask_pii;
        let db_port = self.cfg.forgeway_config.database.as_ref().map(|d| d.port);
        let worker_id = self.cfg.worker_id.clone();
        let sanitized_job = sanitize_fork_token(job_id);
        let source_owned = source_dir.to_string();
        let lane_names: Vec<String> = lanes.iter().map(|s| (*s).to_string()).collect();

        tokio::task::spawn_blocking(move || -> Result<Vec<ForkHandle>, WorkerError> {
            let mut created: Vec<ForkHandle> = Vec::with_capacity(lane_names.len());
            for lane in lane_names {
                let nonce = FORK_NONCE.fetch_add(1, Ordering::Relaxed);
                let fork_id = build_safe_fork_id(&sanitized_job, &lane, nonce);
                let spec = ForkSpec {
                    fork_id,
                    source_dir: source_owned.clone(),
                    target_root: target_root.clone(),
                    backend,
                    mask_pii,
                    mask_salt: format!("fw-worker-{worker_id}-{sanitized_job}-{lane}"),
                    virtual_time_offset_sec: 0,
                    db_port,
                    egress_stub_endpoint: None,
                };
                match fork_mgr.create_fork(&spec) {
                    Ok(handle) => {
                        if let Err(err) = store.upsert_fork(&handle) {
                            let _ = fork_mgr.destroy_fork(&handle.fork_id);
                            for prev in &created {
                                let _ = fork_mgr.destroy_fork(&prev.fork_id);
                                let _ = store.remove_fork(&prev.fork_id);
                            }
                            return Err(WorkerError::StateStore(err));
                        }
                        created.push(handle);
                    }
                    Err(err) => {
                        for prev in &created {
                            let _ = fork_mgr.destroy_fork(&prev.fork_id);
                            let _ = store.remove_fork(&prev.fork_id);
                        }
                        return Err(WorkerError::Fork(err));
                    }
                }
            }
            Ok(created)
        })
        .await
        .map_err(|e| WorkerError::TaskJoin(e.to_string()))?
    }

    async fn cleanup_ephemeral_forks(&self, fork_ids: &[String]) {
        if fork_ids.is_empty() {
            return;
        }
        let fork_mgr = self.fork_manager.clone();
        let store = Arc::clone(&self.state_store);
        let ids: Vec<String> = fork_ids.to_vec();

        let _ = tokio::task::spawn_blocking(move || {
            for fork_id in ids {
                let _ = fork_mgr.destroy_fork(&fork_id);
                let _ = store.remove_fork(&fork_id);
            }
        })
        .await;
    }

    async fn persist_run_and_receipt(
        &self,
        job: &ControlJob,
        decision: &fw_protocol::GateDecision,
        receipt: &fw_protocol::SignedAuditReceipt,
    ) -> Result<ProofRunSummary, WorkerError> {
        let store = Arc::clone(&self.state_store);
        let receipt_clone = receipt.clone();
        let run_seed = format!(
            "{}:{}:{}:{}:{}",
            job.job_id,
            job.repo,
            job.pr_number.unwrap_or(0),
            job.commit_sha,
            receipt.receipt_id
        );
        let run_id = format!("run-{}", &sha256_hex(run_seed.as_bytes())[..12]);
        let summary = ProofRunSummary {
            run_id,
            created_at_utc: now_utc_rfc3339(),
            repo: job.repo.clone(),
            pr_number: job.pr_number,
            candidate_commit: job.commit_sha.clone(),
            decision: decision.clone(),
            receipt_id: Some(receipt.receipt_id.clone()),
            tri_fork_p99_delta_ms: None,
            browser_diff_pixels: None,
        };
        let summary_out = summary.clone();

        tokio::task::spawn_blocking(move || -> Result<(), WorkerError> {
            store.save_receipt(&receipt_clone)?;
            store.record_proof_run(&summary)?;
            Ok(())
        })
        .await
        .map_err(|e| WorkerError::TaskJoin(e.to_string()))??;

        Ok(summary_out)
    }
}

fn validate_ed25519_pubkey_hex(raw: &str) -> Result<(), WorkerError> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(WorkerError::InvalidConfig(
            "pinned_control_plane_pubkey_hex must be 64 hexadecimal characters (32-byte Ed25519 key)"
                .to_string(),
        ));
    }
    Ok(())
}

fn non_empty_opt(opt: Option<&str>) -> Option<&str> {
    opt.map(str::trim).filter(|s| !s.is_empty())
}

fn extract_base_commit(raw_value: &Value, fallback: &str) -> String {
    raw_value
        .pointer("/base_commit")
        .or_else(|| raw_value.pointer("/pull_request/base/sha"))
        .or_else(|| raw_value.pointer("/merge_group/base_sha"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
        .to_string()
}

fn extract_webhook_actor(raw_value: &Value) -> Option<String> {
    raw_value
        .pointer("/sender/login")
        .or_else(|| raw_value.pointer("/pull_request/user/login"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn sanitize_fork_token(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "job".to_string()
    } else if trimmed.len() > 48 {
        trimmed[..48].to_string()
    } else {
        trimmed.to_string()
    }
}

fn build_safe_fork_id(sanitized_job: &str, lane: &str, nonce: u64) -> String {
    let raw = format!("wk-{sanitized_job}-{lane}-{nonce}");
    if raw.len() > 120 {
        raw[..120].to_string()
    } else {
        raw
    }
}
