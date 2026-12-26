//! Unified Forgeway v1.0 orchestrator merging all 17 workspace crates:
//! - `fw-protocol` (shared `forgeway.toml` & cross-subsystem contracts across AWS, GCP & Azure)
//! - `fw-gate` (IaC blast-radius, SQL migration governance, AI Review Council, Ed25519 DSSE & Change Log)
//! - `fw-fork` (CoW directory/DB cloning, relational SQLite & deterministic PII/secret masking)
//! - `fw-replay` (L7 recording proxy, egress stubbing, Tri-Fork & live SQLite migration lock proof)
//! - `fw-browser` (supervised stock Headless Chrome CDP controller, pure-Rust PNG codec & Twin-Fork `DeFlaker`)
//! - `fw-forge-mcp` (SQLite WAL state store, live GitHub/GitLab REST, Slack ChatOps & 12/25-tool `2026-07-28` MCP)
//! - `fw-incident` (PagerDuty/Datadog/OTel alert parser, pre-incident snapshot selector, fix-prover)
//! - `fw-control` (HTTP/SSE control plane, OpenAPI 3.1, OIDC JWT auth, signed audit log & VPC job queue)
//! - `fw-ui` (Air-gapped interactive Web Console + PWA Web Push & `ratatui` Terminal UI)
//! - `fw-cloud` (OpenTofu AWS, GCP & Azure BYOC Fork-Pool, OIDC, cross-cloud autoscaling & Flux OCI generator)
//! - `fw-runner` (GitHub Actions workflow runner, deterministic record/replay bundles & SLSA v1.0)
//! - `fw-agent` (live Seatbelt/Bubblewrap OS sandbox, autonomous remediation loop, `GitInject` & BYOK OTel GenAI)
//! - `fw-worker` (Outbound-only VPC cluster daemon verifying Ed25519 `SignedJobEnvelope`s)
//! - `fw-drift` (AWS/GCP/Azure drift detector, `0-diff` OpenTofu importer, stack catalogue, CEL & Wasm check VM)
//! - `fw-rollout` (Canary SLO `provider.web`, Merge Queue, cross-language TIA, Flaky Quarantine & Release Feedback)
//! - `fw-telemetry` (OTLP Telemetry Gateway, Prometheus scraper, Perses dashboards, SLO alarms & AWS emulator)

pub mod compare_engine;
pub mod detect;
pub mod iac_setup;
pub mod init;
pub mod invariants;

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use fw_agent::{
    export_synthesized_profile_tests, run_auto_measure_pipeline, AgentError, AutoMeasureContext,
};
use fw_control::{
    verify_action_audit_entry, ActionAuditStore, AuditSurface, ClusterJobSigner, JobQueue,
    SignedActionAuditEntry,
};
use fw_forge_mcp::{
    render_pr_proof_comment, render_pr_proof_comment_with_council, ForgeMcpError,
    ForgewayPlatformExtensions, PrApprovalRecord, StateStore,
};
use fw_fork::ForkManager;
use fw_gate::{
    evaluate_ai_council, evaluate_ai_council_live, evaluate_gate, score_plan_json,
    sign_changelog_entry, sign_receipt, verify_changelog_entry, verify_receipt, AiCouncilLlmConfig,
    AiCouncilReview, AiReviewInput, ChangeLogRecordInput, ReceiptSigner, SignedChangeLogEntry,
};
use fw_incident::IncidentStore;
use fw_protocol::{
    now_utc_rfc3339, sha256_hex, AutoMeasureRequest, AutoMeasureResponse, CiInitRequest,
    CiInitResponse, CiOptimizationReport, CiOptimizationRequest, ConsolePrApproval,
    DashboardSnapshot, ExportProfileTestsRequest, ExportProfileTestsResponse, ExternalCheckSignal,
    ForgewayConfig, ForgewayOperations, ForkHandle, ForkSpec, GateDecision, IacBlastRadiusReport,
    IncidentReport, ProofBundleInput, ProofRunSummary, ProtocolError, ReplayCorpus, RiskLevel,
    SignedAuditReceipt, TestReplayRequest, TestReplayResult, TestSourceInspection,
};
use fw_rollout::{FlakyTestStore, ReleaseFeedbackStore};
use fw_runner::{init_ci_workflow, optimize_ci_pipeline};
use fw_telemetry::{
    build_aws_live_overview_with_cached_edge, build_fork_topology_graph,
    compute_feature_portfolio_aggregate, evaluate_promql_instant, evaluate_promql_range,
    format_cli_alarm_banner, generate_service_observability, list_prometheus_labels,
    load_emulator_status_file, load_live_aws_edge_file, load_replay_sessions_for_console,
    ActiveAlarm, AlarmEngine, AlarmStore, TelemetryStore,
};
use fw_ui::{
    execute_workspace_test_replay, inspect_workspace_test_source, AckAlarmRequest,
    ApprovePrRequest, ConsoleExtendedSnapshot, DestroyForkRequest, InteractiveConsoleHandler,
    PushSubscriptionRegistry, PushSubscriptionRequest, PushSubscriptionStore, UiError,
    VapidKeyPair,
};

/// Unified runtime engine wiring forks, state store, incidents, telemetry, alarms, audit log, job queue, policy config, and DSSE signing.
pub struct ForgewayEngine {
    root_dir: PathBuf,
    state_dir: PathBuf,
    config: ForgewayConfig,
    fork_manager: ForkManager,
    store: Arc<StateStore>,
    incident_store: Arc<IncidentStore>,
    telemetry_store: Arc<TelemetryStore>,
    alarm_store: Arc<AlarmStore>,
    audit_store: Arc<ActionAuditStore>,
    flaky_store: Arc<FlakyTestStore>,
    push_registry: PushSubscriptionRegistry,
    push_store: Arc<PushSubscriptionStore>,
    vapid_keys: VapidKeyPair,
    job_queue: Arc<JobQueue>,
    signer: ReceiptSigner,
}

/// Reads `<root_dir>/forgeway.toml` when present, returning `Ok(None)` **only** when
/// `symlink_metadata` reports [`std::io::ErrorKind::NotFound`]. A dangling symlink,
/// symlink loop, directory, non-regular file, or unreadable `forgeway.toml` returns an
/// error naming `forgeway.toml` rather than silently falling back to defaults.
pub fn read_forgeway_toml_raw(root_dir: &Path) -> anyhow::Result<Option<(PathBuf, String)>> {
    let cfg_path = root_dir.join("forgeway.toml");
    let link_meta = match fs::symlink_metadata(&cfg_path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            anyhow::bail!("cannot inspect {}: {e}", cfg_path.display());
        }
    };
    let meta = match fs::metadata(&cfg_path) {
        Ok(meta) => meta,
        Err(e)
            if link_meta.file_type().is_symlink() && e.kind() == std::io::ErrorKind::NotFound =>
        {
            anyhow::bail!("{} is a dangling symlink: {e}", cfg_path.display());
        }
        Err(e) => {
            anyhow::bail!("cannot read {}: {e}", cfg_path.display());
        }
    };
    if meta.is_dir() {
        anyhow::bail!(
            "{} is a directory, expected a regular file",
            cfg_path.display()
        );
    }
    if !meta.is_file() {
        anyhow::bail!("{} is not a regular file", cfg_path.display());
    }
    let raw = fs::read_to_string(&cfg_path)
        .map_err(|e| anyhow::anyhow!("cannot read {}: {e}", cfg_path.display()))?;
    Ok(Some((cfg_path, raw)))
}

/// Confines a path read from `forgeway.toml` so it stays strictly inside `root_dir`:
/// rejects empty strings, NUL bytes, absolute paths, `..` parent traversal, and any
/// symlink component along the relative path (or canonical escape outside `root_dir`).
pub fn confine_config_path_within_root(
    root_dir: &Path,
    raw: &str,
    field_name: &str,
) -> anyhow::Result<PathBuf> {
    if raw.trim().is_empty() || raw.contains('\0') {
        anyhow::bail!(
            "invalid `{field_name}` in forgeway.toml: path must not be empty or contain NUL bytes"
        );
    }
    let rel = Path::new(raw);
    if rel.is_absolute() {
        anyhow::bail!(
            "refusing absolute path `{raw}` in `{field_name}` from forgeway.toml: \
             repository config paths must stay inside the repository root; pass the CLI flag explicitly for external paths"
        );
    }

    let canon_root = fs::canonicalize(root_dir).map_err(|e| {
        anyhow::anyhow!(
            "cannot resolve repository root `{}` while validating `{field_name}`: {e}",
            root_dir.display()
        )
    })?;

    let mut cursor = canon_root.clone();
    let mut saw_normal = false;
    let mut missing = false;
    for comp in rel.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                anyhow::bail!(
                    "refusing path `{raw}` in `{field_name}` from forgeway.toml: \
                     must stay inside the repository root without `..` or root prefixes"
                );
            }
            Component::Normal(seg) => {
                saw_normal = true;
                cursor.push(seg);
                if !missing {
                    match fs::symlink_metadata(&cursor) {
                        Ok(meta) => {
                            if meta.file_type().is_symlink() {
                                anyhow::bail!(
                                    "refusing symlink `{}` referenced by `{field_name}` in forgeway.toml",
                                    cursor.display()
                                );
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                            missing = true;
                        }
                        Err(e) => {
                            anyhow::bail!(
                                "cannot inspect `{}` referenced by `{field_name}` in forgeway.toml: {e}",
                                cursor.display()
                            );
                        }
                    }
                }
            }
        }
    }

    if !saw_normal {
        anyhow::bail!(
            "invalid `{field_name}` in forgeway.toml: `{raw}` must name a path inside the repository"
        );
    }

    if !missing {
        let canon = fs::canonicalize(&cursor).map_err(|e| {
            anyhow::anyhow!(
                "cannot resolve `{}` referenced by `{field_name}` in forgeway.toml: {e}",
                cursor.display()
            )
        })?;
        if !canon.starts_with(&canon_root) {
            anyhow::bail!(
                "refusing `{field_name}` path `{raw}` in forgeway.toml: resolves outside repository root `{}`",
                canon_root.display()
            );
        }
    }

    Ok(root_dir.join(rel))
}

impl ForgewayEngine {
    /// Opens or initializes the `.forgeway` runtime directory inside `root_dir`.
    pub fn open_or_default(root_dir: impl AsRef<Path>) -> anyhow::Result<Self> {
        let root_dir = root_dir.as_ref().to_path_buf();
        let state_dir = root_dir.join(".forgeway");
        match fs::symlink_metadata(&state_dir) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    anyhow::bail!(
                        "refusing to follow symlink for state directory at {}",
                        state_dir.display()
                    );
                }
                if !meta.is_dir() {
                    anyhow::bail!(
                        "state directory path {} exists and is not a directory",
                        state_dir.display()
                    );
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir_all(&state_dir)?;
            }
            Err(e) => {
                anyhow::bail!(
                    "cannot inspect state directory {}: {e}",
                    state_dir.display()
                );
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700))?;
        }

        let config = match read_forgeway_toml_raw(&root_dir)? {
            Some((cfg_path, raw)) => ForgewayConfig::from_toml_str(&raw)
                .map_err(|e| anyhow::anyhow!("{}: {e}", cfg_path.display()))?,
            None => ForgewayConfig::named(project_name_of(&root_dir)),
        };

        let fork_manager = ForkManager::new(state_dir.join("fork-meta"))?;
        let store = Arc::new(StateStore::open(state_dir.join("state.db"))?);
        let incident_store = Arc::new(IncidentStore::open(state_dir.join("incidents.db"))?);
        let telemetry_store = Arc::new(TelemetryStore::open(state_dir.join("telemetry.db"))?);
        let alarm_store = Arc::new(AlarmStore::open(state_dir.join("alarms.db"))?);
        let audit_store = Arc::new(ActionAuditStore::open(state_dir.join("audit.db"))?);
        let flaky_store = Arc::new(FlakyTestStore::open(state_dir.join("flaky.db"))?);
        let push_registry = PushSubscriptionRegistry::new();
        let push_store = Arc::new(PushSubscriptionStore::open(state_dir.join("push-subs.db"))?);
        let vapid_keys = push_store.load_or_create_vapid_keypair()?;
        let job_queue = Arc::new(JobQueue::open(state_dir.join("jobs.db"))?);
        let signer = load_or_create_signer(&state_dir.join("signing.seed"))?;

        Ok(Self {
            root_dir,
            state_dir,
            config,
            fork_manager,
            store,
            incident_store,
            telemetry_store,
            alarm_store,
            audit_store,
            flaky_store,
            push_registry,
            push_store,
            vapid_keys,
            job_queue,
            signer,
        })
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn config(&self) -> &ForgewayConfig {
        &self.config
    }

    pub fn fork_manager(&self) -> &ForkManager {
        &self.fork_manager
    }

    pub fn store(&self) -> &StateStore {
        &self.store
    }

    pub fn store_arc(&self) -> Arc<StateStore> {
        Arc::clone(&self.store)
    }

    pub fn incident_store(&self) -> &Arc<IncidentStore> {
        &self.incident_store
    }

    pub fn telemetry_store(&self) -> &Arc<TelemetryStore> {
        &self.telemetry_store
    }

    pub fn alarm_store(&self) -> &Arc<AlarmStore> {
        &self.alarm_store
    }

    pub fn alarm_engine(&self) -> AlarmEngine {
        AlarmEngine::new(Arc::clone(&self.alarm_store))
    }

    pub fn push_store(&self) -> &Arc<PushSubscriptionStore> {
        &self.push_store
    }

    pub fn vapid_keys(&self) -> &VapidKeyPair {
        &self.vapid_keys
    }

    /// Formats a CLI warning banner when one or more alarms are currently `Firing`.
    pub fn active_alarm_banner(&self) -> Option<String> {
        self.alarm_store
            .list_active_alarms()
            .ok()
            .and_then(|alarms| format_cli_alarm_banner(&alarms))
    }

    fn load_prior_rollback_prs(&self, diff_patch: Option<&str>) -> Vec<u64> {
        let fb_db = self.state_dir.join("release-feedback.db");
        if !fb_db.is_file() {
            return Vec::new();
        }
        let Some(patch) = diff_patch else {
            return Vec::new();
        };
        let touched: Vec<String> = patch
            .lines()
            .filter_map(|line| line.strip_prefix("+++ b/"))
            .map(|s| s.trim().to_string())
            .collect();
        if touched.is_empty() {
            return Vec::new();
        }
        ReleaseFeedbackStore::open(&fb_db)
            .ok()
            .and_then(|fb_store| fb_store.historical_risk_floor_for_files(&touched).ok())
            .map(|(_risk, prs)| prs)
            .unwrap_or_default()
    }

    fn extract_proof_run_metrics(&self, bundle: &ProofBundleInput) -> (Option<f64>, Option<u64>) {
        let browser_diff_pixels = bundle
            .browser
            .as_ref()
            .map(|b| b.route_proofs.iter().map(|r| r.diff_pixels).sum::<u64>());

        let profile_p99_delta =
            self.telemetry_store
                .list_feature_profiles(5)
                .ok()
                .and_then(|profiles| {
                    profiles
                        .into_iter()
                        .find(|p| {
                            p.candidate_ref == bundle.candidate_commit
                                || p.app_name == bundle.repo
                                || p.app_name == self.config.project.name
                        })
                        .map(|p| p.delta.p99_delta_ms)
                });

        let tri_fork_p99_delta_ms = if let Some(ref tf) = bundle.tri_fork {
            profile_p99_delta
                .or_else(|| {
                    tf.db_lock_proof
                        .as_ref()
                        .map(|l| l.max_access_exclusive_ms as f64)
                })
                .or(Some(0.0))
        } else {
            profile_p99_delta
        };

        (tri_fork_p99_delta_ms, browser_diff_pixels)
    }

    fn collect_checks_ran(council_check_name: &str, bundle: &ProofBundleInput) -> Vec<String> {
        let mut checks_ran = vec![council_check_name.to_string()];
        if bundle.tri_fork.is_some() {
            checks_ran.push("tri-fork-replay".to_string());
        }
        if bundle.browser.is_some() {
            checks_ran.push("deterministic-browser".to_string());
        }
        if bundle.iac.is_some() {
            checks_ran.push("iac-blast-radius".to_string());
        }
        if bundle.sql_lint.is_some() {
            checks_ran.push("sql-migration-lint".to_string());
        }
        checks_ran
    }

    /// Evaluates a proof bundle together with the 3-role AI Review Council, resolves any
    /// stored Slack/Forge human approvals, emits a signed DSSE receipt, renders the single
    /// PR Proof Comment (with council table), and appends an Ed25519 `SignedChangeLogEntry`.
    pub fn prove_evaluate_with_council(
        &self,
        mut bundle: ProofBundleInput,
        diff_patch: Option<&str>,
        what_changed: &str,
        why_changed: &str,
    ) -> Result<
        (
            GateDecision,
            SignedAuditReceipt,
            AiCouncilReview,
            SignedChangeLogEntry,
            String,
        ),
        ProtocolError,
    > {
        let mut approval_source = if bundle.approving_actor.is_some() {
            "explicit".to_string()
        } else {
            "policy".to_string()
        };

        if bundle.approving_actor.is_none() {
            if let Some(pr) = bundle.pr_number {
                if let Some(rec) = self
                    .store
                    .get_pr_approval(&bundle.repo, pr, &bundle.candidate_commit)
                    .map_err(forge_err_to_protocol)?
                {
                    approval_source = rec.source.clone();
                    if rec.approved {
                        bundle.approving_actor = Some(rec.actor_handle);
                    } else {
                        bundle.external_signals.push(ExternalCheckSignal {
                            source: format!("human-rejection:{}", rec.source),
                            passed: false,
                            raised_risk: Some(RiskLevel::High),
                            summary: format!("Rejected by {}", rec.actor_handle),
                        });
                    }
                }
            }
        }

        let prior_rollbacks = self.load_prior_rollback_prs(diff_patch);

        let mut rev_input = AiReviewInput::new(&bundle).with_prior_rollback_prs(&prior_rollbacks);
        if let Some(patch) = diff_patch {
            rev_input = rev_input.with_diff_patch(patch);
        }
        let council = evaluate_ai_council(&rev_input);
        if !council.passed || council.max_severity > RiskLevel::Low {
            let mut sig = council.to_external_check_signal();
            let non_sod_blocking = council
                .findings
                .iter()
                .any(|f| f.blocking && f.rule_id != "FW-SEC-001");
            if !sig.passed
                && !non_sod_blocking
                && bundle.approving_actor.is_some()
                && self.config.approval.require_distinct_approver
            {
                // Preserve `GateAction::BlockedSelfApproval` in `evaluate_gate` when all
                // technical checks passed and the sole blocking council finding is FW-SEC-001.
                sig.passed = true;
            }
            bundle.external_signals.push(sig);
        }

        let decision = evaluate_gate(&self.config, &bundle);
        let receipt = sign_receipt(&self.signer, &bundle, decision.clone())?;
        let comment_md = render_pr_proof_comment_with_council(
            &bundle,
            &decision,
            Some(&receipt),
            Some(&council),
        );

        self.store
            .save_receipt(&receipt)
            .map_err(forge_err_to_protocol)?;

        let run_id_seed = format!(
            "{}:{}:{}:{}",
            bundle.repo,
            bundle.pr_number.unwrap_or(0),
            bundle.candidate_commit,
            receipt.receipt_id
        );
        let run_id = format!("run-{}", &sha256_hex(run_id_seed.as_bytes())[..12]);
        let (tri_fork_p99_delta_ms, browser_diff_pixels) = self.extract_proof_run_metrics(&bundle);
        let summary = ProofRunSummary {
            run_id,
            created_at_utc: now_utc_rfc3339(),
            repo: bundle.repo.clone(),
            pr_number: bundle.pr_number,
            candidate_commit: bundle.candidate_commit.clone(),
            decision: decision.clone(),
            receipt_id: Some(receipt.receipt_id.clone()),
            tri_fork_p99_delta_ms,
            browser_diff_pixels,
        };
        self.store
            .record_proof_run(&summary)
            .map_err(forge_err_to_protocol)?;

        let checks_ran = Self::collect_checks_ran("ai-review-council", &bundle);

        let approved_by = bundle
            .approving_actor
            .clone()
            .unwrap_or_else(|| format!("mode:{:?}", decision.effective_mode));
        let changelog_entry = sign_changelog_entry(
            &self.signer,
            ChangeLogRecordInput {
                repo: bundle.repo,
                pr_number: bundle.pr_number,
                commit_sha: bundle.candidate_commit,
                what_changed: what_changed.to_string(),
                why_changed: why_changed.to_string(),
                checks_ran,
                ai_council_passed: council.passed,
                approved_by,
                approval_source,
                gate_action: decision.action,
                receipt_id: Some(receipt.receipt_id.clone()),
            },
        )?;
        self.store
            .save_changelog_entry(&changelog_entry)
            .map_err(forge_err_to_protocol)?;

        Ok((decision, receipt, council, changelog_entry, comment_md))
    }

    /// Evaluates a proof bundle using the live 3-role concurrent HTTPS BYOK AI Review Council
    /// (`evaluate_ai_council_live`), anchored on the deterministic static floor, then signs the
    /// DSSE receipt and Change Log entry.
    pub async fn prove_evaluate_with_live_council(
        &self,
        mut bundle: ProofBundleInput,
        diff_patch: Option<&str>,
        llm_config: &AiCouncilLlmConfig,
        what_changed: &str,
        why_changed: &str,
    ) -> Result<
        (
            GateDecision,
            SignedAuditReceipt,
            AiCouncilReview,
            SignedChangeLogEntry,
            String,
        ),
        ProtocolError,
    > {
        let mut approval_source = if bundle.approving_actor.is_some() {
            "explicit".to_string()
        } else {
            "policy".to_string()
        };

        if bundle.approving_actor.is_none() {
            if let Some(pr) = bundle.pr_number {
                if let Some(rec) = self
                    .store
                    .get_pr_approval(&bundle.repo, pr, &bundle.candidate_commit)
                    .map_err(forge_err_to_protocol)?
                {
                    approval_source = rec.source.clone();
                    if rec.approved {
                        bundle.approving_actor = Some(rec.actor_handle);
                    } else {
                        bundle.external_signals.push(ExternalCheckSignal {
                            source: format!("human-rejection:{}", rec.source),
                            passed: false,
                            raised_risk: Some(RiskLevel::High),
                            summary: format!("Rejected by {}", rec.actor_handle),
                        });
                    }
                }
            }
        }

        let prior_rollbacks = self.load_prior_rollback_prs(diff_patch);
        let mut rev_input = AiReviewInput::new(&bundle).with_prior_rollback_prs(&prior_rollbacks);
        if let Some(patch) = diff_patch {
            rev_input = rev_input.with_diff_patch(patch);
        }
        let council = evaluate_ai_council_live(&rev_input, llm_config).await?;
        if !council.passed || council.max_severity > RiskLevel::Low {
            let mut sig = council.to_external_check_signal();
            let non_sod_blocking = council
                .findings
                .iter()
                .any(|f| f.blocking && f.rule_id != "FW-SEC-001");
            if !sig.passed
                && !non_sod_blocking
                && bundle.approving_actor.is_some()
                && self.config.approval.require_distinct_approver
            {
                // Preserve `GateAction::BlockedSelfApproval` in `evaluate_gate` when all
                // technical checks passed and the sole blocking council finding is FW-SEC-001.
                sig.passed = true;
            }
            bundle.external_signals.push(sig);
        }

        let decision = evaluate_gate(&self.config, &bundle);
        let receipt = sign_receipt(&self.signer, &bundle, decision.clone())?;
        let comment_md = render_pr_proof_comment_with_council(
            &bundle,
            &decision,
            Some(&receipt),
            Some(&council),
        );
        self.store
            .save_receipt(&receipt)
            .map_err(forge_err_to_protocol)?;

        let run_id_seed = format!(
            "{}:{}:{}:{}",
            bundle.repo,
            bundle.pr_number.unwrap_or(0),
            bundle.candidate_commit,
            receipt.receipt_id
        );
        let run_id = format!("run-{}", &sha256_hex(run_id_seed.as_bytes())[..12]);
        let (tri_fork_p99_delta_ms, browser_diff_pixels) = self.extract_proof_run_metrics(&bundle);
        self.store
            .record_proof_run(&ProofRunSummary {
                run_id,
                created_at_utc: now_utc_rfc3339(),
                repo: bundle.repo.clone(),
                pr_number: bundle.pr_number,
                candidate_commit: bundle.candidate_commit.clone(),
                decision: decision.clone(),
                receipt_id: Some(receipt.receipt_id.clone()),
                tri_fork_p99_delta_ms,
                browser_diff_pixels,
            })
            .map_err(forge_err_to_protocol)?;

        let checks_ran = Self::collect_checks_ran("ai-review-council-live", &bundle);
        let approved_by = bundle
            .approving_actor
            .clone()
            .unwrap_or_else(|| format!("mode:{:?}", decision.effective_mode));
        let changelog_entry = sign_changelog_entry(
            &self.signer,
            ChangeLogRecordInput {
                repo: bundle.repo,
                pr_number: bundle.pr_number,
                commit_sha: bundle.candidate_commit,
                what_changed: what_changed.to_string(),
                why_changed: why_changed.to_string(),
                checks_ran,
                ai_council_passed: council.passed,
                approved_by,
                approval_source,
                gate_action: decision.action,
                receipt_id: Some(receipt.receipt_id.clone()),
            },
        )?;
        self.store
            .save_changelog_entry(&changelog_entry)
            .map_err(forge_err_to_protocol)?;

        Ok((decision, receipt, council, changelog_entry, comment_md))
    }

    pub fn changelog_verify(
        &self,
        entry: &SignedChangeLogEntry,
        public_key_hex: &str,
    ) -> Result<bool, ProtocolError> {
        Ok(verify_changelog_entry(entry, public_key_hex)?)
    }

    pub fn job_queue(&self) -> &Arc<JobQueue> {
        &self.job_queue
    }

    pub fn audit_store(&self) -> &Arc<ActionAuditStore> {
        &self.audit_store
    }

    pub fn flaky_store(&self) -> &Arc<FlakyTestStore> {
        &self.flaky_store
    }

    pub fn push_registry(&self) -> &PushSubscriptionRegistry {
        &self.push_registry
    }

    pub fn record_audit(
        &self,
        surface: AuditSurface,
        actor: &str,
        action: &str,
        target: &str,
        allowed: bool,
        detail: &serde_json::Value,
    ) -> Result<SignedActionAuditEntry, ProtocolError> {
        Ok(self.audit_store.record_signed_action(
            &self.signer,
            surface,
            actor,
            action,
            target,
            allowed,
            detail,
        )?)
    }

    pub fn audit_verify(
        &self,
        entry: &SignedActionAuditEntry,
        public_key_hex: &str,
    ) -> Result<bool, ProtocolError> {
        Ok(verify_action_audit_entry(entry, public_key_hex)?)
    }

    pub fn signer(&self) -> &ReceiptSigner {
        &self.signer
    }

    pub fn cluster_job_signer(&self) -> ClusterJobSigner {
        ClusterJobSigner::from_receipt_signer(self.signer.clone())
    }

    pub fn public_key_hex(&self) -> String {
        self.signer.public_key_hex()
    }

    /// Collects a live cross-subsystem [`DashboardSnapshot`] for `forgeway ui` and `forgeway tui`.
    pub fn dashboard_snapshot(&self) -> Result<DashboardSnapshot, ProtocolError> {
        let active_forks = self.fork_manager.list_forks()?;
        let recent_runs = self
            .store
            .list_proof_runs(50)
            .map_err(forge_err_to_protocol)?;
        let recent_receipts = self
            .store
            .list_receipts(50)
            .map_err(forge_err_to_protocol)?;
        let recent_incidents = self.incident_store.list_incidents(50)?;
        let queued_jobs = self.job_queue.list_jobs(50)?;

        Ok(DashboardSnapshot {
            project_name: self.config.project.name.clone(),
            approval_mode: self.config.approval.mode,
            cloud: self.config.project.cloud,
            public_key_hex: self.public_key_hex(),
            active_forks,
            recent_runs,
            recent_receipts,
            recent_incidents,
            queued_jobs,
        })
    }

    /// Executes automatic diff-exploring, route/TIA/agent workload discovery, and isolated
    /// dual-fork A/B profiling on this repository.
    pub async fn auto_measure(
        &self,
        req: &AutoMeasureRequest,
    ) -> Result<AutoMeasureResponse, AgentError> {
        let alarm_eng = self.alarm_engine();
        let ctx = AutoMeasureContext {
            root_dir: &self.root_dir,
            state_dir: &self.state_dir,
            config: &self.config,
            signer: &self.signer,
            state_store: &self.store,
            telemetry_store: &self.telemetry_store,
            alarm_engine: Some(&alarm_eng),
        };
        run_auto_measure_pipeline(&ctx, req).await
    }

    /// Synchronous thread-scoped wrapper around [`Self::auto_measure`] safe to invoke from both
    /// synchronous stdio/blocking threads and active Tokio worker threads.
    pub fn auto_measure_blocking(
        &self,
        req: &AutoMeasureRequest,
    ) -> Result<AutoMeasureResponse, ProtocolError> {
        let joined = std::thread::scope(|s| {
            s.spawn(|| {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| ProtocolError::Operation(format!("tokio runtime init: {e}")))?;
                rt.block_on(self.auto_measure(req))
                    .map_err(ProtocolError::from)
            })
            .join()
        });
        match joined {
            Ok(res) => res,
            Err(_) => Err(ProtocolError::Operation(
                "auto_measure_blocking worker thread panicked".to_string(),
            )),
        }
    }

    /// Exports archived sandbox-verified tests and replay corpus from a completed auto-measure
    /// profile into a repository-relative directory.
    pub fn export_profile_tests(
        &self,
        req: &ExportProfileTestsRequest,
    ) -> Result<ExportProfileTestsResponse, ProtocolError> {
        export_synthesized_profile_tests(&self.root_dir, &self.state_dir, req)
            .map_err(ProtocolError::from)
    }

    /// Bootstraps a parallelized, cached CI workflow wired with Forgeway proof gates.
    pub fn ci_init(&self, req: &CiInitRequest) -> Result<CiInitResponse, ProtocolError> {
        init_ci_workflow(&self.root_dir, &self.config, req).map_err(ProtocolError::from)
    }

    /// Analyzes and optimizes repository CI pipeline speed (with optional Dual-Fork empirical verification).
    pub fn ci_optimize(
        &self,
        req: &CiOptimizationRequest,
    ) -> Result<CiOptimizationReport, ProtocolError> {
        optimize_ci_pipeline(&self.root_dir, &self.config, req).map_err(ProtocolError::from)
    }
}

impl ForgewayOperations for ForgewayEngine {
    fn fork_create(&self, spec: ForkSpec) -> Result<ForkHandle, ProtocolError> {
        let handle = self.fork_manager.create_fork(&spec)?;
        self.store
            .upsert_fork(&handle)
            .map_err(forge_err_to_protocol)?;
        Ok(handle)
    }

    fn fork_list(&self) -> Result<Vec<ForkHandle>, ProtocolError> {
        let handles = self.fork_manager.list_forks()?;
        Ok(handles)
    }

    fn fork_destroy(&self, fork_id: &str) -> Result<bool, ProtocolError> {
        let removed = self.fork_manager.destroy_fork(fork_id)?;
        let _ = self
            .store
            .remove_fork(fork_id)
            .map_err(forge_err_to_protocol)?;
        Ok(removed)
    }

    fn plan_score(&self, raw_plan_json: &str) -> Result<IacBlastRadiusReport, ProtocolError> {
        Ok(score_plan_json(raw_plan_json, None)?)
    }

    fn prove_evaluate(
        &self,
        mut bundle: ProofBundleInput,
    ) -> Result<(GateDecision, SignedAuditReceipt, String), ProtocolError> {
        if bundle.approving_actor.is_none() {
            if let Some(pr) = bundle.pr_number {
                if let Some(rec) = self
                    .store
                    .get_pr_approval(&bundle.repo, pr, &bundle.candidate_commit)
                    .map_err(forge_err_to_protocol)?
                {
                    if rec.approved {
                        bundle.approving_actor = Some(rec.actor_handle);
                    } else {
                        bundle.external_signals.push(ExternalCheckSignal {
                            source: format!("human-rejection:{}", rec.source),
                            passed: false,
                            raised_risk: Some(RiskLevel::High),
                            summary: format!("Rejected by {}", rec.actor_handle),
                        });
                    }
                }
            }
        }
        let decision = evaluate_gate(&self.config, &bundle);
        let receipt = sign_receipt(&self.signer, &bundle, decision.clone())?;
        let comment_md = render_pr_proof_comment(&bundle, &decision, Some(&receipt));

        self.store
            .save_receipt(&receipt)
            .map_err(forge_err_to_protocol)?;

        let run_id_seed = format!(
            "{}:{}:{}:{}",
            bundle.repo,
            bundle.pr_number.unwrap_or(0),
            bundle.candidate_commit,
            receipt.receipt_id
        );
        let run_id = format!("run-{}", &sha256_hex(run_id_seed.as_bytes())[..12]);
        let (tri_fork_p99_delta_ms, browser_diff_pixels) = self.extract_proof_run_metrics(&bundle);
        let summary = ProofRunSummary {
            run_id,
            created_at_utc: now_utc_rfc3339(),
            repo: bundle.repo.clone(),
            pr_number: bundle.pr_number,
            candidate_commit: bundle.candidate_commit.clone(),
            decision: decision.clone(),
            receipt_id: Some(receipt.receipt_id.clone()),
            tri_fork_p99_delta_ms,
            browser_diff_pixels,
        };
        self.store
            .record_proof_run(&summary)
            .map_err(forge_err_to_protocol)?;

        Ok((decision, receipt, comment_md))
    }

    fn receipt_verify(
        &self,
        receipt: &SignedAuditReceipt,
        public_key_hex: &str,
    ) -> Result<bool, ProtocolError> {
        Ok(verify_receipt(receipt, public_key_hex)?)
    }
}

impl InteractiveConsoleHandler for ForgewayEngine {
    fn extended_snapshot(&self) -> Result<ConsoleExtendedSnapshot, ProtocolError> {
        let snapshot = self.dashboard_snapshot()?;
        let active_alarms = self
            .alarm_store
            .list_active_alarms()
            .map_err(|e| ProtocolError::Operation(e.to_string()))?;
        let discovered = self
            .telemetry_store
            .discovered_services()
            .map_err(|e| ProtocolError::Operation(e.to_string()))?;
        let obs = generate_service_observability(&self.config, &discovered, 0.99, 250.0);
        let changelog = self
            .store
            .list_changelog_entries(50)
            .map_err(forge_err_to_protocol)?;
        let feature_profiles = self
            .telemetry_store
            .list_feature_profiles(100)
            .map_err(|e| ProtocolError::Operation(e.to_string()))?;
        let telemetry_summary = self
            .telemetry_store
            .console_summary()
            .map_err(|e| ProtocolError::Operation(e.to_string()))?;
        let aws_emulator =
            load_emulator_status_file(&self.state_dir.join("aws-emulator-status.json"));
        let cached_aws_edge = load_live_aws_edge_file(&self.state_dir.join("aws-edge-live.json"));
        let aws_live = build_aws_live_overview_with_cached_edge(
            &self.config,
            &feature_profiles,
            cached_aws_edge,
        );
        let feature_aggregate = compute_feature_portfolio_aggregate(&feature_profiles);
        let fork_topology = build_fork_topology_graph(
            &self.config,
            &snapshot.active_forks,
            &telemetry_summary,
            aws_emulator.as_ref(),
            aws_live.as_ref(),
        );
        let replay_sessions = load_replay_sessions_for_console(
            Some(&self.state_dir),
            &self.config,
            &snapshot.active_forks,
            &snapshot.recent_runs,
            Some(&self.telemetry_store),
        );
        let pr_approvals: Vec<ConsolePrApproval> = self
            .store
            .list_pr_approvals(100)
            .map_err(forge_err_to_protocol)?
            .into_iter()
            .map(ConsolePrApproval::from)
            .collect();
        Ok(ConsoleExtendedSnapshot {
            snapshot,
            active_alarms,
            dashboards: obs.dashboards,
            changelog,
            push_subscriptions_count: self
                .push_store
                .len()
                .unwrap_or_else(|_| self.push_registry.len()),
            feature_profiles,
            telemetry_summary,
            aws_emulator,
            aws_live,
            feature_aggregate,
            fork_topology,
            replay_sessions,
            pr_approvals,
        })
    }

    fn ack_alarm(&self, req: AckAlarmRequest) -> Result<ActiveAlarm, ProtocolError> {
        let updated = self
            .alarm_engine()
            .acknowledge_alarm(&req.alarm_id, &req.actor)
            .map_err(|e| ProtocolError::Operation(e.to_string()))?;
        self.record_audit(
            AuditSurface::Console,
            &req.actor,
            "alarm.ack",
            &req.alarm_id,
            true,
            &serde_json::json!({ "service": updated.service }),
        )?;
        Ok(updated)
    }

    fn approve_pr(&self, req: ApprovePrRequest) -> Result<serde_json::Value, ProtocolError> {
        let resolved_repo = if req.repo.trim().is_empty() {
            self.config.project.name.clone()
        } else {
            req.repo.trim().to_string()
        };
        let record = PrApprovalRecord {
            repo: resolved_repo,
            pr_number: req.pr_number,
            commit_sha: req.commit_sha.clone(),
            actor_handle: req.actor.clone(),
            approved: req.approved,
            source: "console".to_string(),
            recorded_at_utc: now_utc_rfc3339(),
        };
        self.store
            .record_pr_approval(&record)
            .map_err(forge_err_to_protocol)?;
        let target = format!("{}#{}", record.repo, record.pr_number);
        self.record_audit(
            AuditSurface::Console,
            &record.actor_handle,
            if record.approved {
                "pr.approve"
            } else {
                "pr.reject"
            },
            &target,
            true,
            &serde_json::json!({
                "commit_sha": record.commit_sha,
                "approved": record.approved,
            }),
        )?;
        serde_json::to_value(&record).map_err(|e| ProtocolError::Serialization(e.to_string()))
    }

    fn destroy_fork(&self, req: DestroyForkRequest) -> Result<bool, ProtocolError> {
        let removed = ForgewayOperations::fork_destroy(self, &req.fork_id)?;
        self.record_audit(
            AuditSurface::Console,
            "console-operator",
            "fork.destroy",
            &req.fork_id,
            true,
            &serde_json::json!({ "removed": removed }),
        )?;
        Ok(removed)
    }

    fn register_push_subscription(
        &self,
        sub: PushSubscriptionRequest,
    ) -> Result<(), ProtocolError> {
        let count = self
            .push_store
            .upsert(&sub)
            .map_err(|e| ProtocolError::Operation(e.to_string()))?;
        let _ = self.push_registry.upsert(sub.clone());
        self.record_audit(
            AuditSurface::Console,
            "console-pwa",
            "push.subscribe",
            &sub.endpoint,
            true,
            &serde_json::json!({ "push_subscriptions_count": count }),
        )?;
        Ok(())
    }

    fn vapid_public_key_base64url(&self) -> Option<String> {
        Some(self.vapid_keys.public_key_base64url())
    }

    fn query_promql_instant(
        &self,
        query: &str,
        time_sec: Option<f64>,
    ) -> Result<serde_json::Value, UiError> {
        let eval_time_ms = time_sec
            .filter(|t| t.is_finite())
            .map(|t| (t * 1_000.0).round() as i64);
        let res = evaluate_promql_instant(&self.telemetry_store, query, eval_time_ms)
            .map_err(|e| UiError::Http(e.to_string()))?;
        Ok(res.to_prometheus_api_json())
    }

    fn query_promql_range(
        &self,
        query: &str,
        start_sec: f64,
        end_sec: f64,
        step_sec: f64,
    ) -> Result<serde_json::Value, UiError> {
        let start_ms = (start_sec * 1_000.0).round() as i64;
        let end_ms = (end_sec * 1_000.0).round() as i64;
        let step_ms = ((step_sec * 1_000.0).round() as i64).max(1);
        let res = evaluate_promql_range(&self.telemetry_store, query, start_ms, end_ms, step_ms)
            .map_err(|e| UiError::Http(e.to_string()))?;
        Ok(res.to_prometheus_api_json())
    }

    fn list_promql_labels(&self) -> Result<Vec<String>, UiError> {
        list_prometheus_labels(&self.telemetry_store).map_err(|e| UiError::Http(e.to_string()))
    }

    fn inspect_test_source(
        &self,
        test_id: &str,
        test_name: &str,
    ) -> Result<TestSourceInspection, ProtocolError> {
        Ok(inspect_workspace_test_source(
            Some(&self.root_dir),
            &self.config,
            test_id,
            test_name,
        ))
    }

    fn replay_test(&self, req: TestReplayRequest) -> Result<TestReplayResult, ProtocolError> {
        let mut forks = self.store.list_forks().map_err(forge_err_to_protocol)?;
        if let Ok(live_forks) = self.fork_manager.list_forks() {
            for fh in live_forks {
                if !forks.iter().any(|existing| existing.fork_id == fh.fork_id) {
                    forks.push(fh);
                }
            }
        }
        let runs = self
            .store
            .list_proof_runs(50)
            .map_err(forge_err_to_protocol)?;

        let result = execute_workspace_test_replay(
            Some(&self.root_dir),
            Some(&self.state_dir),
            &self.config,
            &forks,
            &runs,
            Some(&self.telemetry_store),
            &req,
        );

        let _ = self.record_audit(
            AuditSurface::Console,
            "console-operator",
            "test.replay",
            &result.test_id,
            result.passed,
            &serde_json::json!({
                "test_name": result.test_name,
                "fork_id": result.fork_id,
                "session_id": result.session_id,
                "passed": result.passed,
                "duration_ms": result.duration_ms,
                "assertions_count": result.assertions.len(),
            }),
        );

        Ok(result)
    }

    fn auto_measure_profile(
        &self,
        req: AutoMeasureRequest,
    ) -> Result<AutoMeasureResponse, ProtocolError> {
        let resp = self.auto_measure_blocking(&req)?;
        let _ = self.record_audit(
            AuditSurface::Console,
            "console-operator",
            "profile.auto_measure",
            &resp.profile.profile_id,
            true,
            &serde_json::json!({
                "feature_name": resp.profile.feature_name,
                "baseline_ref": resp.profile.baseline_ref,
                "candidate_ref": resp.profile.candidate_ref,
                "verdict": resp.profile.delta.verdict,
                "mode": resp.discovery.mode,
                "discovered_routes": resp.discovery.discovered_routes.len(),
                "measured_tests": resp.discovery.measured_test_targets.len(),
            }),
        );
        Ok(resp)
    }

    fn export_profile_tests(
        &self,
        req: ExportProfileTestsRequest,
    ) -> Result<ExportProfileTestsResponse, ProtocolError> {
        let resp = ForgewayEngine::export_profile_tests(self, &req)?;
        let _ = self.record_audit(
            AuditSurface::Console,
            "console-operator",
            "profile.export_tests",
            &resp.profile_id,
            true,
            &serde_json::json!({
                "target_dir": resp.target_dir,
                "exported_files": resp.exported_files,
            }),
        );
        Ok(resp)
    }

    fn ci_init(&self, req: CiInitRequest) -> Result<CiInitResponse, ProtocolError> {
        let resp = ForgewayEngine::ci_init(self, &req)?;
        let _ = self.record_audit(
            AuditSurface::Console,
            "console-operator",
            "ci.init",
            &resp.workflow_path,
            true,
            &serde_json::json!({
                "language": resp.detected_language,
                "written": resp.written,
            }),
        );
        Ok(resp)
    }

    fn ci_optimize(
        &self,
        req: CiOptimizationRequest,
    ) -> Result<CiOptimizationReport, ProtocolError> {
        let resp = ForgewayEngine::ci_optimize(self, &req)?;
        let _ = self.record_audit(
            AuditSurface::Console,
            "console-operator",
            "ci.optimize",
            &resp.source_workflow_path,
            true,
            &serde_json::json!({
                "report_id": resp.report_id,
                "speedup_factor": resp.speedup_factor,
                "verified_empirically": resp.verified_empirically,
                "preserved_test_count": resp.preserved_test_count,
            }),
        );
        Ok(resp)
    }
}

impl ForgewayPlatformExtensions for ForgewayEngine {
    fn status_snapshot(&self) -> Result<DashboardSnapshot, ProtocolError> {
        self.dashboard_snapshot()
    }

    fn alarm_list(&self, active_only: bool) -> Result<Vec<ActiveAlarm>, ProtocolError> {
        if active_only {
            self.alarm_store
                .list_active_alarms()
                .map_err(|e| ProtocolError::Operation(e.to_string()))
        } else {
            self.alarm_store
                .list_alarms(None)
                .map_err(|e| ProtocolError::Operation(e.to_string()))
        }
    }

    fn alarm_ack(&self, alarm_id: &str, actor: &str) -> Result<ActiveAlarm, ProtocolError> {
        self.alarm_engine()
            .acknowledge_alarm(alarm_id, actor)
            .map_err(|e| ProtocolError::Operation(e.to_string()))
    }

    fn incident_list(&self, limit: usize) -> Result<Vec<IncidentReport>, ProtocolError> {
        Ok(self.incident_store.list_incidents(limit)?)
    }

    fn changelog_list(&self, limit: usize) -> Result<Vec<SignedChangeLogEntry>, ProtocolError> {
        self.store
            .list_changelog_entries(limit)
            .map_err(forge_err_to_protocol)
    }

    fn pr_approve(
        &self,
        repo: &str,
        pr_number: u64,
        commit_sha: &str,
        actor: &str,
        approved: bool,
    ) -> Result<PrApprovalRecord, ProtocolError> {
        let record = PrApprovalRecord {
            repo: repo.to_string(),
            pr_number,
            commit_sha: commit_sha.to_string(),
            actor_handle: actor.to_string(),
            approved,
            source: "mcp".to_string(),
            recorded_at_utc: now_utc_rfc3339(),
        };
        self.store
            .record_pr_approval(&record)
            .map_err(forge_err_to_protocol)?;
        Ok(record)
    }

    fn profile_auto_measure(
        &self,
        req: AutoMeasureRequest,
    ) -> Result<AutoMeasureResponse, ProtocolError> {
        self.auto_measure_blocking(&req)
    }

    fn ci_optimize_pipeline(
        &self,
        req: CiOptimizationRequest,
    ) -> Result<CiOptimizationReport, ProtocolError> {
        self.ci_optimize(&req)
    }

    fn compare_branch(
        &self,
        mut req: fw_protocol::CompareBranchRequest,
    ) -> Result<fw_protocol::CompareBranchResponse, ProtocolError> {
        if let Some(ref mig) = req.migrations_dir {
            confine_mcp_workspace_path(self.root_dir(), mig, "compare_branch.migrations_dir")?;
        }
        if let Some(ref db) = req.live_db {
            if !compare_engine::is_postgres_dsn(db) {
                confine_mcp_workspace_path(self.root_dir(), db, "compare_branch.live_db")?;
            }
        }
        if let Some(ref corpus) = req.corpus_path {
            confine_mcp_workspace_path(self.root_dir(), corpus, "compare_branch.corpus_path")?;
        }
        for (field, val) in [
            ("compare_branch.base_a_db", req.base_a_db.as_deref()),
            ("compare_branch.base_b_db", req.base_b_db.as_deref()),
            ("compare_branch.candidate_db", req.candidate_db.as_deref()),
        ] {
            if let Some(db) = val {
                if !compare_engine::is_postgres_dsn(db) {
                    confine_mcp_workspace_path(self.root_dir(), db, field)?;
                }
            }
        }
        if let Some(ref oa) = req.openapi_path {
            confine_mcp_workspace_path(self.root_dir(), oa, "compare_branch.openapi_path")?;
        }
        // Keep normalized trimmed strings if unchanged
        req.migrations_dir = req.migrations_dir.map(|s| s.trim().to_string());
        self.compare_branch_blocking(&req)
    }

    fn verify_properties(
        &self,
        req: fw_protocol::VerifyPropertiesRequest,
    ) -> Result<fw_protocol::VerifyPropertiesResponse, ProtocolError> {
        for (field, val) in [
            ("verify_properties.base_a_db", req.base_a_db.as_deref()),
            ("verify_properties.base_b_db", req.base_b_db.as_deref()),
            (
                "verify_properties.candidate_db",
                req.candidate_db.as_deref(),
            ),
        ] {
            if let Some(db) = val {
                if !compare_engine::is_postgres_dsn(db) {
                    confine_mcp_workspace_path(self.root_dir(), db, field)?;
                }
            }
        }
        if let Some(ref oa) = req.openapi_path {
            confine_mcp_workspace_path(self.root_dir(), oa, "verify_properties.openapi_path")?;
        }
        self.verify_properties_blocking(&req)
    }

    fn verify_diff_mutations(
        &self,
        req: fw_protocol::VerifyDiffMutationsRequest,
    ) -> Result<fw_protocol::VerifyDiffMutationsResponse, ProtocolError> {
        self.verify_diff_mutations_blocking(&req)
    }

    fn sql_prove(
        &self,
        req: fw_protocol::SqlProveRequest,
    ) -> Result<fw_protocol::SqlProveResponse, ProtocolError> {
        confine_mcp_workspace_path(
            self.root_dir(),
            &req.migrations_dir,
            "sql_prove.migrations_dir",
        )?;
        if let Some(ref db) = req.live_db {
            if !compare_engine::is_postgres_dsn(db) {
                confine_mcp_workspace_path(self.root_dir(), db, "sql_prove.live_db")?;
            }
        }
        self.sql_prove_blocking(&req)
    }

    fn replay_traffic(
        &self,
        req: fw_protocol::ReplayTrafficRequest,
    ) -> Result<fw_protocol::TriForkProofReport, ProtocolError> {
        confine_mcp_workspace_path(
            self.root_dir(),
            &req.corpus_path,
            "replay_traffic.corpus_path",
        )?;
        self.replay_traffic_blocking(&req)
    }

    fn browser_prove(
        &self,
        req: fw_protocol::BrowserProveRequest,
    ) -> Result<fw_protocol::BrowserProofReport, ProtocolError> {
        self.browser_prove_blocking(&req)
    }

    fn inspect_trace(
        &self,
        req: fw_protocol::InspectTraceRequest,
    ) -> Result<fw_protocol::InspectTraceResponse, ProtocolError> {
        self.inspect_trace(&req)
    }

    fn ui_extended_snapshot(&self) -> Result<serde_json::Value, ProtocolError> {
        let ext = InteractiveConsoleHandler::extended_snapshot(self)?;
        let mut val =
            serde_json::to_value(&ext).map_err(|e| ProtocolError::Serialization(e.to_string()))?;
        if let Some(obj) = val.as_object_mut() {
            obj.insert(
                "workspace_root".to_string(),
                serde_json::Value::String(self.root_dir().display().to_string()),
            );
        }
        Ok(val)
    }

    fn ui_test_source(
        &self,
        test_id: &str,
        test_name: &str,
    ) -> Result<TestSourceInspection, ProtocolError> {
        InteractiveConsoleHandler::inspect_test_source(self, test_id, test_name)
    }

    fn ui_replay_test(&self, req: TestReplayRequest) -> Result<TestReplayResult, ProtocolError> {
        InteractiveConsoleHandler::replay_test(self, req)
    }

    fn ui_export_tests(
        &self,
        req: ExportProfileTestsRequest,
    ) -> Result<ExportProfileTestsResponse, ProtocolError> {
        InteractiveConsoleHandler::export_profile_tests(self, req)
    }
}

fn confine_mcp_workspace_path(
    root_dir: &Path,
    raw: &str,
    field_name: &str,
) -> Result<PathBuf, ProtocolError> {
    confine_config_path_within_root(root_dir, raw.trim(), field_name)
        .map_err(|e| ProtocolError::InvalidConfig(e.to_string()))
}

fn forge_err_to_protocol(err: ForgeMcpError) -> ProtocolError {
    ProtocolError::Operation(err.to_string())
}

fn load_or_create_signer(seed_path: &Path) -> anyhow::Result<ReceiptSigner> {
    if let Ok(meta) = fs::symlink_metadata(seed_path) {
        if meta.file_type().is_symlink() {
            anyhow::bail!(
                "refusing to follow symlink for signing seed at {}",
                seed_path.display()
            );
        }
        let raw_hex = fs::read_to_string(seed_path)?;
        Ok(ReceiptSigner::from_seed_hex(raw_hex.trim())?)
    } else {
        use rand::rngs::OsRng;
        use rand::RngCore;
        use std::io::Write;

        let mut seed = [0u8; 32];
        OsRng.fill_bytes(&mut seed);
        let hex_seed = hex::encode(seed);

        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(seed_path)?;
            file.write_all(hex_seed.as_bytes())?;
        }
        #[cfg(not(unix))]
        {
            let mut file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(seed_path)?;
            file.write_all(hex_seed.as_bytes())?;
        }

        Ok(ReceiptSigner::from_seed_bytes(seed))
    }
}

/// The project name used when there is no `forgeway.toml`: the directory's name. Nothing
/// else is assumed, so no database, cloud or approval override (`docs/init.md`).
fn project_name_of(root_dir: &Path) -> String {
    root_dir
        .canonicalize()
        .ok()
        .as_deref()
        .unwrap_or(root_dir)
        .file_name()
        .and_then(|s| s.to_str())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| "forgeway-service".to_string())
}

/// Persists a [`ReplayCorpus`] JSON file under `<state_dir>/replays/<safe_corpus_id>.json`
/// so the interactive Web Console (`forgeway ui`) can expose recorded request/SQL/egress
/// hops in its timeline scrubber.
pub fn persist_replay_corpus_in_state_dir(
    state_dir: &Path,
    corpus: &ReplayCorpus,
) -> std::io::Result<PathBuf> {
    let replays_dir = state_dir.join("replays");
    fs::create_dir_all(&replays_dir)?;
    let raw_id = corpus.corpus_id.trim();
    let mut safe_id: String = raw_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    if safe_id.is_empty() {
        safe_id = "corpus".to_string();
    }
    let target_path = replays_dir.join(format!("{safe_id}.json"));
    let json_bytes = serde_json::to_vec_pretty(corpus)
        .map_err(|e| std::io::Error::other(format!("serialize ReplayCorpus: {e}")))?;
    fs::write(&target_path, json_bytes)?;
    Ok(target_path)
}

/// Resolves the headless browser binary from `--binary` / `FORGEWAY_BROWSER_BINARY` or a
/// validated system Chrome/Chromium installation path in `[browser].binary_path`.
/// Rejects relative paths, repo-local scripts, and non-system binaries from `forgeway.toml`.
pub fn resolve_safe_browser_binary(
    cli_or_env: Option<String>,
    config_binary: Option<&str>,
    repo_root: &Path,
) -> Result<Option<String>, ProtocolError> {
    if let Some(explicit) = cli_or_env {
        if explicit.trim().is_empty() || explicit.contains('\0') {
            return Err(ProtocolError::InvalidConfig(
                "invalid `--binary` / `FORGEWAY_BROWSER_BINARY` value".to_string(),
            ));
        }
        return Ok(Some(explicit));
    }
    let Some(raw) = config_binary else {
        return Ok(None);
    };
    if raw.trim().is_empty() || raw.contains('\0') {
        return Err(ProtocolError::InvalidConfig(
            "invalid `[browser].binary_path` in forgeway.toml".to_string(),
        ));
    }
    let candidate = Path::new(raw);
    if !candidate.is_absolute()
        || candidate
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(ProtocolError::InvalidConfig(format!(
            "refusing untrusted relative `[browser].binary_path = {raw:?}` from forgeway.toml: \
             pass `--binary <path>` or set `FORGEWAY_BROWSER_BINARY` explicitly"
        )));
    }
    if let (Ok(canon_root), Ok(canon_bin)) =
        (fs::canonicalize(repo_root), fs::canonicalize(candidate))
    {
        if canon_bin.starts_with(&canon_root) {
            return Err(ProtocolError::InvalidConfig(format!(
                "refusing repo-local `[browser].binary_path = {raw:?}` from forgeway.toml: \
                 pass `--binary <path>` or set `FORGEWAY_BROWSER_BINARY` explicitly"
            )));
        }
    }
    let file_name = candidate
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let allowed_name = matches!(
        file_name,
        "Google Chrome"
            | "Google Chrome for Testing"
            | "Chromium"
            | "chrome"
            | "chromium"
            | "chromium-browser"
            | "google-chrome"
            | "google-chrome-stable"
            | "chrome-headless-shell"
    );
    let allowed_prefix = candidate.starts_with("/Applications/")
        || candidate.starts_with("/usr/bin/")
        || candidate.starts_with("/usr/local/bin/")
        || candidate.starts_with("/opt/homebrew/bin/")
        || candidate.starts_with("/opt/google/chrome/")
        || candidate.starts_with("/snap/bin/");
    if !allowed_name || !allowed_prefix {
        return Err(ProtocolError::InvalidConfig(format!(
            "refusing untrusted `[browser].binary_path = {raw:?}` from forgeway.toml: \
             only standard system Chrome/Chromium paths are allowed in repository config; \
             pass `--binary <path>` or set `FORGEWAY_BROWSER_BINARY` explicitly"
        )));
    }
    Ok(Some(raw.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_safe_browser_binary_rejects_untrusted_repo_config_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let err_rel = resolve_safe_browser_binary(None, Some("./evil.sh"), tmp.path()).unwrap_err();
        assert!(err_rel.to_string().contains("refusing untrusted relative"));
        let err_sys = resolve_safe_browser_binary(None, Some("/bin/sh"), tmp.path()).unwrap_err();
        assert!(err_sys
            .to_string()
            .contains("only standard system Chrome/Chromium"));
        let ok_chrome = resolve_safe_browser_binary(
            None,
            Some("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
            tmp.path(),
        )
        .unwrap();
        assert_eq!(
            ok_chrome.as_deref(),
            Some("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
        );
    }

    #[cfg(unix)]
    #[test]
    fn open_or_default_refuses_dangling_symlink_directory_or_unreadable_forgeway_toml() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        // Absent forgeway.toml falls back cleanly to directory name.
        let bare = tempfile::tempdir().unwrap();
        let engine = ForgewayEngine::open_or_default(bare.path()).unwrap();
        assert!(!engine.config().project.name.is_empty());

        // Dangling symlink forgeway.toml must fail rather than silently fall back.
        let dangling = tempfile::tempdir().unwrap();
        symlink("missing.toml", dangling.path().join("forgeway.toml")).unwrap();
        let err = ForgewayEngine::open_or_default(dangling.path())
            .err()
            .expect("dangling symlink forgeway.toml must error");
        assert!(
            err.to_string().contains("forgeway.toml"),
            "expected error naming forgeway.toml, got: {err:#}"
        );

        // Symlink loop forgeway.toml must fail rather than silently fall back.
        let looped = tempfile::tempdir().unwrap();
        symlink("forgeway.toml", looped.path().join("forgeway.toml")).unwrap();
        let err = ForgewayEngine::open_or_default(looped.path())
            .err()
            .expect("symlink loop forgeway.toml must error");
        assert!(
            err.to_string().contains("forgeway.toml"),
            "expected error naming forgeway.toml, got: {err:#}"
        );

        // Directory named forgeway.toml must fail rather than silently fall back.
        let as_dir = tempfile::tempdir().unwrap();
        fs::create_dir(as_dir.path().join("forgeway.toml")).unwrap();
        let err = ForgewayEngine::open_or_default(as_dir.path())
            .err()
            .expect("directory forgeway.toml must error");
        assert!(
            err.to_string().contains("forgeway.toml"),
            "expected error naming forgeway.toml, got: {err:#}"
        );

        // Unreadable forgeway.toml (when not running as root) must fail naming forgeway.toml.
        let unreadable = tempfile::tempdir().unwrap();
        let cfg = unreadable.path().join("forgeway.toml");
        fs::write(&cfg, "[project]\nname = \"secret\"\n").unwrap();
        fs::set_permissions(&cfg, fs::Permissions::from_mode(0o000)).unwrap();
        let can_read_as_root = fs::read_to_string(&cfg).is_ok();
        if !can_read_as_root {
            let err = ForgewayEngine::open_or_default(unreadable.path())
                .err()
                .expect("unreadable forgeway.toml must error");
            fs::set_permissions(&cfg, fs::Permissions::from_mode(0o600)).unwrap();
            assert!(
                err.to_string().contains("forgeway.toml"),
                "expected error naming forgeway.toml, got: {err:#}"
            );
        } else {
            fs::set_permissions(&cfg, fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn open_or_default_refuses_symlinked_state_dir() {
        use std::os::unix::fs::symlink;

        let outside = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        symlink(outside.path(), repo.path().join(".forgeway")).unwrap();

        let err = ForgewayEngine::open_or_default(repo.path())
            .err()
            .expect("symlinked .forgeway must be refused");
        assert!(
            err.to_string().contains(".forgeway") && err.to_string().contains("symlink"),
            "expected symlink refusal for .forgeway, got: {err:#}"
        );
        assert!(
            fs::read_dir(outside.path()).unwrap().next().is_none(),
            "outside target directory must remain untouched"
        );

        let repo_dangling = tempfile::tempdir().unwrap();
        symlink(
            repo_dangling.path().join("nowhere"),
            repo_dangling.path().join(".forgeway"),
        )
        .unwrap();
        let err = ForgewayEngine::open_or_default(repo_dangling.path())
            .err()
            .expect("dangling symlink .forgeway must be refused");
        assert!(
            err.to_string().contains(".forgeway") && err.to_string().contains("symlink"),
            "expected symlink refusal for dangling .forgeway, got: {err:#}"
        );
    }
}
