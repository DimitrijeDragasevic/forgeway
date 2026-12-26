//! Async Hyper HTTP/1.1 control-plane server and real-time Server-Sent Events (`/api/v1/events`)
//! stream for GitHub webhooks, signed VPC runner job claims, state inspection, and live telemetry.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use bytes::Bytes;
use fw_forge_mcp::{PrApprovalRecord, StateStore};
use fw_incident::IncidentStore;
use fw_protocol::{
    now_utc_rfc3339, sha256_hex, ApprovalMode, AutoMeasureRequest, CiInitRequest,
    CiOptimizationRequest, ConsolePrApproval, ControlEvent, ControlJob, DashboardSnapshot,
    ExportProfileTestsRequest, ForgewayConfig, ForkHandle, ProofRunSummary, SignedAuditReceipt,
    TelemetryConsoleSummary, TestReplayRequest,
};
use fw_runner::{init_ci_workflow, optimize_ci_pipeline};
use fw_telemetry::{
    build_aws_live_overview_with_cached_edge, build_fork_topology_graph,
    compute_feature_portfolio_aggregate, evaluate_promql_instant, evaluate_promql_range,
    generate_service_observability, list_prometheus_labels, load_emulator_status_file,
    load_live_aws_edge_file, load_replay_sessions_for_console, parse_prom_step_ms,
    parse_prom_timestamp_ms, AlarmEngine, AlarmStore, TelemetryError, TelemetryStore,
};
use fw_ui::{
    execute_workspace_test_replay, inspect_workspace_test_source,
    validate_push_subscription_request, AckAlarmRequest, ApprovePrRequest, ConsoleDistAssets,
    ConsoleExtendedSnapshot, DestroyForkRequest, PushSubscriptionRegistry, PushSubscriptionRequest,
    PushSubscriptionStore, VapidKeyPair, CONTENT_SECURITY_POLICY, ICON_SVG, INDEX_HTML,
    MANIFEST_JSON, SERVICE_WORKER_JS,
};
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Body, Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc, oneshot, watch, Semaphore};
use tokio::task::{JoinHandle, JoinSet};

use crate::envelope::{sign_job_envelope, ClusterJobSigner};
use crate::error::ControlError;
use crate::github_webhook::{
    handle_github_webhook_event_with_delivery, parse_github_webhook_job, verify_github_signature,
    WebhookIngestOutcome,
};
use crate::oidc_audit::{
    build_openapi_v3_1_spec, verify_oidc_jwt, ActionAuditStore, AuditSurface,
    AuthenticatedPrincipal, OidcConfig, OidcJwksVerifier, SignedActionAuditEntry,
};
use crate::pg_store::PostgresControlStore;
use crate::queue::{CompletedJobResult, JobQueue};
use fw_gate::{verify_receipt, ReceiptSigner};

/// Maximum permitted HTTP POST request body size (16 MiB).
pub const MAX_POST_BODY_BYTES: usize = 16 * 1024 * 1024;
/// Maximum concurrent HTTP connections served simultaneously.
pub const MAX_CONCURRENT_CONNECTIONS: usize = 256;
/// Timeout applied while reading HTTP/1.1 request headers (slowloris defense).
pub const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(15);

const DEFAULT_LEASE_REAPER_INTERVAL: Duration = Duration::from_secs(30);
const DEFAULT_LEASE_TIMEOUT_SECS: i64 = 300;
const EVENT_RING_CAPACITY: usize = 256;
const EVENT_BROADCAST_CAPACITY: usize = 256;
const DEFAULT_LIST_LIMIT: usize = 100;
const MAX_LIST_LIMIT: usize = 1_000;
const PROOF_PREDICATE_TYPE_V1: &str = "https://forgeway.io/attestation/proof/v1";

/// Authentication and webhook verification settings for [`ControlPlaneServer`].
#[derive(Clone, Default)]
pub struct ControlPlaneConfig {
    pub webhook_secret: Option<Vec<u8>>,
    pub agent_bearer_token: Option<String>,
}

impl std::fmt::Debug for ControlPlaneConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlPlaneConfig")
            .field(
                "webhook_secret",
                &self.webhook_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "agent_bearer_token",
                &self.agent_bearer_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// Request payload for `POST /api/v1/jobs/claim`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimJobRequest {
    pub worker_id: String,
}

/// Request payload for `POST /api/v1/jobs/complete`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompleteJobRequest {
    pub job_id: String,
    pub worker_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_summary: Option<Value>,
}

/// Response payload for `POST /api/v1/jobs/complete`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompleteJobResponse {
    pub job_id: String,
    pub worker_id: String,
    pub completed: bool,
}

/// Response payload for `GET /api/v1/jobs`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobsListResponse {
    pub jobs: Vec<ControlJob>,
}

/// Response payload for `GET /api/v1/state`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlStateResponse {
    pub active_forks: Vec<ForkHandle>,
    pub proof_runs: Vec<ProofRunSummary>,
    pub audit_receipts: Vec<SignedAuditReceipt>,
    #[serde(default)]
    pub completed_job_results: Vec<CompletedJobResult>,
}

/// Response payload for `GET /api/v1/audit`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditListResponse {
    pub entries: Vec<SignedActionAuditEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub principal: Option<AuthenticatedPrincipal>,
}

/// Async HTTP/SSE control-plane server coordinating webhooks, job leases, state queries,
/// OIDC JWT authentication, signed action audit logs, and live `ControlEvent` broadcasts.
pub struct ControlPlaneServer {
    queue: Arc<JobQueue>,
    state_store: Arc<StateStore>,
    job_signer: Arc<ClusterJobSigner>,
    config: ControlPlaneConfig,
    project_name: String,
    approval_mode: ApprovalMode,
    allow_unauthenticated_loopback: bool,
    bound_is_loopback: AtomicBool,
    trusted_receipt_pubkeys: Vec<String>,
    lease_reaper_interval: Duration,
    lease_timeout_secs: i64,
    oidc_config: Option<OidcConfig>,
    jwks_verifier: Option<Arc<OidcJwksVerifier>>,
    pg_store: Option<Arc<PostgresControlStore>>,
    pg_audit_signer: Option<ReceiptSigner>,
    audit_target: Option<(Arc<ActionAuditStore>, ReceiptSigner)>,
    telemetry_store: Option<Arc<TelemetryStore>>,
    alarm_store: Option<Arc<AlarmStore>>,
    incident_store: Option<Arc<IncidentStore>>,
    push_store: Option<Arc<PushSubscriptionStore>>,
    push_registry: PushSubscriptionRegistry,
    vapid_keys: Option<VapidKeyPair>,
    fallback_vapid_pub: String,
    forgeway_config: Option<ForgewayConfig>,
    repo_root: Option<PathBuf>,
    bound_addr: Mutex<Option<SocketAddr>>,
    event_seq: AtomicU64,
    recent_events: Mutex<VecDeque<ControlEvent>>,
    event_tx: broadcast::Sender<ControlEvent>,
}

impl std::fmt::Debug for ControlPlaneServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlPlaneServer")
            .field("public_key_hex", &self.job_signer.public_key_hex())
            .field("config", &self.config)
            .field(
                "oidc_enabled",
                &(self.oidc_config.is_some() || self.jwks_verifier.is_some()),
            )
            .field("postgres_enabled", &self.pg_store.is_some())
            .field(
                "audit_enabled",
                &(self.audit_target.is_some() || self.pg_store.is_some()),
            )
            .finish_non_exhaustive()
    }
}

impl ControlPlaneServer {
    /// Constructs a new control-plane server wired to `queue`, `state_store`, `job_signer`, and `config`.
    pub fn new(
        queue: Arc<JobQueue>,
        state_store: Arc<StateStore>,
        job_signer: Arc<ClusterJobSigner>,
        config: ControlPlaneConfig,
    ) -> Self {
        let (event_tx, _) = broadcast::channel(EVENT_BROADCAST_CAPACITY);
        Self {
            queue,
            state_store,
            job_signer,
            config,
            project_name: "forgeway-control-plane".to_string(),
            approval_mode: ApprovalMode::Ask,
            allow_unauthenticated_loopback: true,
            bound_is_loopback: AtomicBool::new(true),
            trusted_receipt_pubkeys: Vec::new(),
            lease_reaper_interval: DEFAULT_LEASE_REAPER_INTERVAL,
            lease_timeout_secs: DEFAULT_LEASE_TIMEOUT_SECS,
            oidc_config: None,
            jwks_verifier: None,
            pg_store: None,
            pg_audit_signer: None,
            audit_target: None,
            telemetry_store: None,
            alarm_store: None,
            incident_store: None,
            push_store: None,
            push_registry: PushSubscriptionRegistry::new(),
            vapid_keys: None,
            fallback_vapid_pub: VapidKeyPair::generate().public_key_base64url(),
            forgeway_config: None,
            repo_root: None,
            bound_addr: Mutex::new(None),
            event_seq: AtomicU64::new(1),
            recent_events: Mutex::new(VecDeque::with_capacity(EVENT_RING_CAPACITY)),
            event_tx,
        }
    }

    /// Configures whether unauthenticated `/api/*` reads are permitted when bound to a loopback
    /// address and OIDC/JWKS is not configured. Non-loopback binds always reject unauthenticated
    /// operation regardless of this flag.
    pub fn with_allow_unauthenticated_loopback(mut self, allow: bool) -> Self {
        self.allow_unauthenticated_loopback = allow;
        self
    }

    /// Registers a trusted Ed25519 receipt verifying public key (hex) used to cryptographically
    /// validate worker-submitted `SignedAuditReceipt`s on `POST /api/v1/jobs/complete`.
    pub fn with_trusted_receipt_pubkey(mut self, pubkey_hex: impl Into<String>) -> Self {
        let clean = pubkey_hex.into().trim().to_string();
        if !clean.is_empty() {
            self.trusted_receipt_pubkeys.push(clean);
        }
        self
    }

    /// Configures the background stale-lease reaper interval and lease expiration timeout.
    pub fn with_lease_reaper(mut self, interval: Duration, lease_timeout_secs: i64) -> Self {
        self.lease_reaper_interval = interval.max(Duration::from_millis(10));
        self.lease_timeout_secs = lease_timeout_secs.max(1);
        self
    }

    /// Configures the project name and default approval mode reported on `/api/snapshot`.
    pub fn with_project_metadata(
        mut self,
        project_name: impl Into<String>,
        approval_mode: ApprovalMode,
    ) -> Self {
        self.project_name = project_name.into();
        self.approval_mode = approval_mode;
        self
    }

    /// Attaches an [`OidcConfig`] enforcing OIDC Bearer JWT verification on `/api/v1/audit`.
    pub fn with_oidc_config(mut self, oidc_config: OidcConfig) -> Self {
        self.oidc_config = Some(oidc_config);
        self
    }

    /// Attaches a live [`OidcJwksVerifier`] enforcing OIDC Discovery + JWKS (`RS256`, `ES256`, `EdDSA`)
    /// Bearer JWT verification on `/api/v1/audit`.
    pub fn with_jwks_verifier(mut self, verifier: Arc<OidcJwksVerifier>) -> Self {
        self.jwks_verifier = Some(verifier);
        self
    }

    /// Attaches an async [`PostgresControlStore`] backing `/webhooks/github`, `/api/v1/jobs*`,
    /// and `/api/v1/audit` over real PostgreSQL.
    pub fn with_postgres_store(mut self, pg_store: Arc<PostgresControlStore>) -> Self {
        self.pg_store = Some(pg_store);
        self
    }

    /// Configures an Ed25519 [`ReceiptSigner`] used to sign control-plane action audit entries
    /// written to an attached [`PostgresControlStore`].
    pub fn with_postgres_audit_signer(mut self, signer: ReceiptSigner) -> Self {
        self.pg_audit_signer = Some(signer);
        self
    }

    /// Attaches a SQLite WAL [`ActionAuditStore`] and Ed25519 [`ReceiptSigner`] so control-plane
    /// mutations (`webhook.github`, `job.claim`, `job.complete`) are automatically signed and persisted.
    pub fn with_audit_store(mut self, store: Arc<ActionAuditStore>, signer: ReceiptSigner) -> Self {
        self.audit_target = Some((store, signer));
        self
    }

    /// Attaches a [`TelemetryStore`] so `/api/extended-snapshot`, `/api/v1/profiles`,
    /// `/api/v1/telemetry/summary`, and `/api/v1/query*` expose live telemetry and profiles.
    pub fn with_telemetry_store(mut self, store: Arc<TelemetryStore>) -> Self {
        self.telemetry_store = Some(store);
        self
    }

    /// Attaches an [`AlarmStore`] so `/api/extended-snapshot` surfaces active SLO alarms
    /// and `POST /api/actions/ack-alarm` acknowledges alarms directly.
    pub fn with_alarm_store(mut self, store: Arc<AlarmStore>) -> Self {
        self.alarm_store = Some(store);
        self
    }

    /// Attaches an [`IncidentStore`] so `/api/snapshot` and `/api/extended-snapshot`
    /// surface recent incident reproduction reports.
    pub fn with_incident_store(mut self, store: Arc<IncidentStore>) -> Self {
        self.incident_store = Some(store);
        self
    }

    /// Attaches a [`PushSubscriptionStore`] backing `POST /api/push/subscribe` and
    /// `push_subscriptions_count` on `/api/extended-snapshot`.
    pub fn with_push_store(mut self, store: Arc<PushSubscriptionStore>) -> Self {
        self.push_store = Some(store);
        self
    }

    /// Configures a persistent [`VapidKeyPair`] for `GET /api/push/vapid-public-key`.
    pub fn with_vapid_keys(mut self, keys: VapidKeyPair) -> Self {
        self.vapid_keys = Some(keys);
        self
    }

    /// Attaches the project's [`ForgewayConfig`] so `cloud`, generated Perses dashboards,
    /// and live `[aws]` deployment metadata are surfaced with full parity to `forgeway ui`.
    pub fn with_forgeway_config(mut self, config: ForgewayConfig) -> Self {
        self.project_name = config.project.name.clone();
        self.approval_mode = config.approval.mode;
        self.forgeway_config = Some(config);
        self
    }

    /// Attaches the repository root directory so `.forgeway/aws-emulator-status.json` is
    /// surfaced automatically on `/api/extended-snapshot`.
    pub fn with_repo_root(mut self, repo_root: PathBuf) -> Self {
        self.repo_root = Some(repo_root);
        self
    }

    /// Borrows the configured [`OidcConfig`], if enabled.
    pub fn oidc_config(&self) -> Option<&OidcConfig> {
        self.oidc_config.as_ref()
    }

    /// Borrows the configured [`OidcJwksVerifier`], if enabled.
    pub fn jwks_verifier(&self) -> Option<&Arc<OidcJwksVerifier>> {
        self.jwks_verifier.as_ref()
    }

    /// Borrows the attached [`PostgresControlStore`], if enabled.
    pub fn postgres_store(&self) -> Option<&Arc<PostgresControlStore>> {
        self.pg_store.as_ref()
    }

    /// Borrows the attached [`ActionAuditStore`], if enabled.
    pub fn audit_store(&self) -> Option<&Arc<ActionAuditStore>> {
        self.audit_target.as_ref().map(|(store, _)| store)
    }

    async fn record_audit(
        &self,
        actor: &str,
        action: &str,
        target: &str,
        allowed: bool,
        detail: Value,
    ) {
        if let Some((store, signer)) = &self.audit_target {
            let store_clone = Arc::clone(store);
            let signer_clone = signer.clone();
            let actor_s = actor.to_string();
            let action_s = action.to_string();
            let target_s = target.to_string();
            let detail_clone = detail.clone();
            match tokio::task::spawn_blocking(move || {
                store_clone.record_signed_action(
                    &signer_clone,
                    AuditSurface::ControlPlane,
                    &actor_s,
                    &action_s,
                    &target_s,
                    allowed,
                    &detail_clone,
                )
            })
            .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(err)) => {
                    eprintln!("fw-control: failed writing SQLite action audit entry: {err}");
                }
                Err(join_err) => {
                    eprintln!("fw-control: SQLite action audit task panicked: {join_err}");
                }
            }
        }
        if let Some(pg) = &self.pg_store {
            let signer_opt = self
                .pg_audit_signer
                .as_ref()
                .or_else(|| self.audit_target.as_ref().map(|(_, s)| s));
            if let Some(signer) = signer_opt {
                if let Err(err) = pg
                    .record_signed_action(
                        signer,
                        AuditSurface::ControlPlane,
                        actor,
                        action,
                        target,
                        allowed,
                        &detail,
                    )
                    .await
                {
                    eprintln!("fw-control: failed writing Postgres action audit entry: {err}");
                }
            }
        }
    }

    /// Borrows the underlying [`JobQueue`].
    pub fn queue(&self) -> &Arc<JobQueue> {
        &self.queue
    }

    /// Borrows the underlying [`StateStore`].
    pub fn state_store(&self) -> &Arc<StateStore> {
        &self.state_store
    }

    /// Borrows the Ed25519 [`ClusterJobSigner`].
    pub fn job_signer(&self) -> &Arc<ClusterJobSigner> {
        &self.job_signer
    }

    /// Returns the hex-encoded Ed25519 public key used to verify claimed job envelopes.
    pub fn public_key_hex(&self) -> String {
        self.job_signer.public_key_hex()
    }

    /// Returns a snapshot of buffered recent [`ControlEvent`]s in ascending sequence order.
    pub fn recent_events(&self) -> Vec<ControlEvent> {
        match self.recent_events.lock() {
            Ok(ring) => ring.iter().cloned().collect(),
            Err(poisoned) => poisoned.into_inner().iter().cloned().collect(),
        }
    }

    /// Subscribes to live [`ControlEvent`] broadcasts.
    pub fn subscribe_events(&self) -> broadcast::Receiver<ControlEvent> {
        self.event_tx.subscribe()
    }

    /// Appends a [`ControlEvent`] to the bounded ring buffer and broadcasts it to live SSE clients.
    pub fn publish_event(
        &self,
        event_type: impl Into<String>,
        summary: impl Into<String>,
        payload: Value,
    ) -> ControlEvent {
        let mut ring = match self.recent_events.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };

        let seq = self.event_seq.fetch_add(1, Ordering::Relaxed);
        let event = ControlEvent {
            seq,
            timestamp_utc: now_utc_rfc3339(),
            event_type: event_type.into(),
            summary: summary.into(),
            payload,
        };

        if ring.len() >= EVENT_RING_CAPACITY {
            ring.pop_front();
        }
        ring.push_back(event.clone());
        let _ = self.event_tx.send(event.clone());
        event
    }

    /// Explicitly enables or disables unauthenticated loopback access (maps to CLI `--insecure-no-auth`).
    pub fn with_insecure_no_auth(mut self, allow: bool) -> Self {
        self.allow_unauthenticated_loopback = allow;
        self
    }

    /// Binds `bind_addr` and starts the async Hyper HTTP/1.1 control-plane & SSE server.
    pub async fn start_http_server(
        self: Arc<Self>,
        bind_addr: SocketAddr,
    ) -> Result<ControlServerHandle, ControlError> {
        if let Some(tok) = self.config.agent_bearer_token.as_deref() {
            if tok.trim().is_empty() {
                return Err(ControlError::InvalidInput(
                    "agent_bearer_token must not be empty or whitespace".to_string(),
                ));
            }
        }
        if let Some(sec) = self.config.webhook_secret.as_deref() {
            if sec.is_empty() || sec.iter().all(|b| b.is_ascii_whitespace()) {
                return Err(ControlError::InvalidInput(
                    "webhook_secret must not be empty or whitespace".to_string(),
                ));
            }
        }
        let is_loopback = bind_addr.ip().is_loopback();
        let has_auth = self.jwks_verifier.is_some()
            || self.oidc_config.is_some()
            || self
                .config
                .agent_bearer_token
                .as_deref()
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
        if !is_loopback && !has_auth {
            return Err(ControlError::InvalidInput(format!(
                "refusing to bind control plane to non-loopback address {bind_addr} without OIDC/JWKS or bearer authentication configured"
            )));
        }
        self.bound_is_loopback.store(is_loopback, Ordering::Relaxed);

        let listener = TcpListener::bind(bind_addr).await?;
        let local_addr = listener.local_addr()?;
        if let Ok(mut guard) = self.bound_addr.lock() {
            *guard = Some(local_addr);
        }

        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let (conn_shutdown_tx, conn_shutdown_rx) = watch::channel(false);

        let reaper_server = Arc::clone(&self);
        let mut reaper_shutdown_rx = conn_shutdown_rx.clone();
        let reaper_handle = tokio::spawn(async move {
            let interval = reaper_server.lease_reaper_interval;
            let lease_timeout_secs = reaper_server.lease_timeout_secs;
            loop {
                tokio::select! {
                    changed = reaper_shutdown_rx.changed() => {
                        if changed.is_err() || *reaper_shutdown_rx.borrow() {
                            break;
                        }
                    }
                    _ = tokio::time::sleep(interval) => {
                        if let Some(pg) = reaper_server.postgres_store() {
                            if let Err(err) = pg.reclaim_stale_leases(lease_timeout_secs).await {
                                eprintln!("fw-control: postgres stale-lease reaper error: {err}");
                            }
                        } else {
                            let queue = Arc::clone(&reaper_server.queue);
                            let cutoff = (chrono::Utc::now()
                                - chrono::Duration::seconds(lease_timeout_secs.max(1)))
                            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                            match tokio::task::spawn_blocking(move || {
                                queue.reclaim_stale_leases(&cutoff, 5)
                            })
                            .await
                            {
                                Ok(Ok(_)) => {}
                                Ok(Err(err)) => {
                                    eprintln!("fw-control: sqlite stale-lease reaper error: {err}");
                                }
                                Err(join_err) => {
                                    eprintln!("fw-control: sqlite stale-lease reaper panicked: {join_err}");
                                }
                            }
                        }
                    }
                }
            }
        });

        let join_handle = tokio::spawn(async move {
            let mut conn_tasks = JoinSet::new();
            let conn_semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_CONNECTIONS));

            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => {
                        let _ = conn_shutdown_tx.send(true);
                        break;
                    }
                    Some(_) = conn_tasks.join_next(), if !conn_tasks.is_empty() => {}
                    accept_res = listener.accept() => {
                        let Ok((stream, _peer)) = accept_res else {
                            continue;
                        };
                        let Ok(permit) = Arc::clone(&conn_semaphore).try_acquire_owned() else {
                            drop(stream);
                            continue;
                        };
                        let _ = stream.set_nodelay(true);
                        let io = TokioIo::new(stream);
                        let server = Arc::clone(&self);
                        let mut watch_rx = conn_shutdown_rx.clone();
                        let svc_shutdown_rx = conn_shutdown_rx.clone();

                        conn_tasks.spawn(async move {
                            let _permit = permit;
                            let svc = service_fn(move |req: Request<Incoming>| {
                                let server = Arc::clone(&server);
                                let shutdown_rx = svc_shutdown_rx.clone();
                                async move {
                                    Ok::<_, Infallible>(
                                        handle_http_request(server, req, shutdown_rx).await,
                                    )
                                }
                            });

                            let conn = http1::Builder::new()
                                .timer(TokioTimer::new())
                                .header_read_timeout(HEADER_READ_TIMEOUT)
                                .serve_connection(io, svc);
                            tokio::pin!(conn);

                            loop {
                                tokio::select! {
                                    res = conn.as_mut() => {
                                        let _ = res;
                                        break;
                                    }
                                    changed = watch_rx.changed() => {
                                        if changed.is_err() || *watch_rx.borrow() {
                                            conn.as_mut().graceful_shutdown();
                                            let _ = conn.as_mut().await;
                                            break;
                                        }
                                    }
                                }
                            }
                        });
                    }
                }
            }

            let _ = reaper_handle.await;
            while conn_tasks.join_next().await.is_some() {}
        });

        Ok(ControlServerHandle {
            local_addr,
            shutdown_tx: Some(shutdown_tx),
            join_handle: Some(join_handle),
        })
    }
}

/// Handle to a running [`ControlPlaneServer`] HTTP/SSE listener.
pub struct ControlServerHandle {
    pub local_addr: SocketAddr,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for ControlServerHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlServerHandle")
            .field("local_addr", &self.local_addr)
            .finish_non_exhaustive()
    }
}

impl ControlServerHandle {
    /// Returns the bound local socket address (useful when binding `127.0.0.1:0`).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Gracefully stops the listener, closes active SSE streams, and awaits connection tasks.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.await;
        }
    }
}

impl Drop for ControlServerHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            jh.abort();
        }
    }
}

enum ControlBody {
    Full(Full<Bytes>),
    Sse(mpsc::Receiver<Bytes>),
}

impl Body for ControlBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match &mut *self {
            ControlBody::Full(inner) => Pin::new(inner).poll_frame(cx),
            ControlBody::Sse(rx) => match rx.poll_recv(cx) {
                Poll::Ready(Some(chunk)) => Poll::Ready(Some(Ok(Frame::data(chunk)))),
                Poll::Ready(None) => Poll::Ready(None),
                Poll::Pending => Poll::Pending,
            },
        }
    }
}

async fn handle_http_request(
    server: Arc<ControlPlaneServer>,
    req: Request<Incoming>,
    shutdown_rx: watch::Receiver<bool>,
) -> Response<ControlBody> {
    let method = req.method().clone();
    let path = req.uri().path().to_owned();
    let query = req.uri().query().map(str::to_owned);

    // Reject forged cross-origin browser requests on all state-changing routes.
    if !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS) {
        if let Some(origin_val) = req.headers().get(header::ORIGIN) {
            let bound = server
                .bound_addr
                .lock()
                .ok()
                .and_then(|g| *g)
                .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 0)));
            let host_header = req
                .headers()
                .get(header::HOST)
                .and_then(|v| v.to_str().ok());
            let origin_ok = origin_val.to_str().is_ok_and(|o| {
                if bound.ip().is_loopback() {
                    is_allowed_loopback_origin(o, bound)
                } else {
                    is_same_origin_for_host(o, host_header)
                }
            });
            if !origin_ok {
                return error_response(
                    StatusCode::FORBIDDEN,
                    "forbidden cross-origin control-plane request",
                );
            }
        }
    }

    match (method, path.as_str()) {
        (Method::GET, "/healthz") => json_response(
            StatusCode::OK,
            &json!({
                "status": "ok",
                "service": "fw-control",
                "public_key_hex": server.public_key_hex(),
            }),
        ),

        (Method::GET, "/readyz") => handle_get_readyz(server).await,

        (Method::GET, "/openapi.json") => json_response(StatusCode::OK, &build_openapi_v3_1_spec()),

        (Method::POST, "/webhooks/github") => handle_post_github_webhook(server, req).await,

        (Method::GET, "/api/v1/jobs") => {
            if let Err(resp) = authorize_api_request(&server, &req).await {
                return *resp;
            }
            let limit = parse_query_usize(query.as_deref(), "limit")
                .unwrap_or(DEFAULT_LIST_LIMIT)
                .min(MAX_LIST_LIMIT);
            if let Some(pg) = server.postgres_store() {
                match pg.list_jobs(limit).await {
                    Ok(jobs) => json_response(StatusCode::OK, &JobsListResponse { jobs }),
                    Err(err) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
                }
            } else {
                let queue = Arc::clone(&server.queue);
                match tokio::task::spawn_blocking(move || queue.list_jobs(limit)).await {
                    Ok(Ok(jobs)) => json_response(StatusCode::OK, &JobsListResponse { jobs }),
                    Ok(Err(err)) => {
                        error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
                    }
                    Err(join_err) => error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("task join error: {join_err}"),
                    ),
                }
            }
        }

        (Method::POST, "/api/v1/jobs/claim") => handle_post_claim(server, req).await,

        (Method::POST, "/api/v1/jobs/complete") => handle_post_complete(server, req).await,

        (Method::GET, "/api/v1/state") => {
            if let Err(resp) = authorize_api_request(&server, &req).await {
                return *resp;
            }
            let limit = parse_query_usize(query.as_deref(), "limit")
                .unwrap_or(DEFAULT_LIST_LIMIT)
                .min(MAX_LIST_LIMIT);
            let store = Arc::clone(&server.state_store);
            let queue = Arc::clone(&server.queue);
            let res = tokio::task::spawn_blocking(
                move || -> Result<ControlStateResponse, ControlError> {
                    let active_forks = store.list_forks()?;
                    let proof_runs = store.list_proof_runs(limit)?;
                    let audit_receipts = store.list_receipts(limit)?;
                    let completed_job_results = queue.list_job_results(limit)?;
                    Ok(ControlStateResponse {
                        active_forks,
                        proof_runs,
                        audit_receipts,
                        completed_job_results,
                    })
                },
            )
            .await;

            match res {
                Ok(Ok(snapshot)) => json_response(StatusCode::OK, &snapshot),
                Ok(Err(err)) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
                Err(join_err) => error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("task join error: {join_err}"),
                ),
            }
        }

        (Method::GET, "/api/snapshot") => {
            if let Err(resp) = authorize_api_request(&server, &req).await {
                return *resp;
            }
            handle_get_snapshot(server, query.as_deref()).await
        }

        (Method::GET, "/api/extended-snapshot") => {
            if let Err(resp) = authorize_api_request(&server, &req).await {
                return *resp;
            }
            handle_get_extended_snapshot(server, query.as_deref()).await
        }

        (Method::GET, "/api/v1/profiles") => {
            if let Err(resp) = authorize_api_request(&server, &req).await {
                return *resp;
            }
            handle_get_profiles(server, query.as_deref()).await
        }

        (Method::GET, "/api/v1/replays") => {
            if let Err(resp) = authorize_api_request(&server, &req).await {
                return *resp;
            }
            let effective_cfg = server
                .forgeway_config
                .clone()
                .unwrap_or_else(|| ForgewayConfig::named(&server.project_name));
            let store = Arc::clone(&server.state_store);
            let (forks, runs) = tokio::task::spawn_blocking(move || {
                (
                    store.list_forks().unwrap_or_default(),
                    store.list_proof_runs(50).unwrap_or_default(),
                )
            })
            .await
            .unwrap_or_default();
            let state_dir = server.repo_root.as_ref().map(|r| r.join(".forgeway"));
            let tel_clone = server.telemetry_store.clone();
            let sessions = tokio::task::spawn_blocking(move || {
                load_replay_sessions_for_console(
                    state_dir.as_deref(),
                    &effective_cfg,
                    &forks,
                    &runs,
                    tel_clone.as_deref(),
                )
            })
            .await
            .unwrap_or_default();
            console_json_response(StatusCode::OK, &json!({ "sessions": sessions }))
        }

        (Method::GET, "/api/v1/tests/source") => {
            if let Err(resp) = authorize_api_request(&server, &req).await {
                return *resp;
            }
            let test_id =
                parse_query_param_decoded(query.as_deref(), "test_id").unwrap_or_default();
            let test_name =
                parse_query_param_decoded(query.as_deref(), "test_name").unwrap_or_default();
            let effective_cfg = server
                .forgeway_config
                .clone()
                .unwrap_or_else(|| ForgewayConfig::named(&server.project_name));
            let repo_root = server.repo_root.clone();
            match tokio::task::spawn_blocking(move || {
                inspect_workspace_test_source(
                    repo_root.as_deref(),
                    &effective_cfg,
                    &test_id,
                    &test_name,
                )
            })
            .await
            {
                Ok(inspection) => console_json_response(StatusCode::OK, &inspection),
                Err(join_err) => console_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("test source inspection task panicked: {join_err}"),
                ),
            }
        }

        (Method::GET, "/api/v1/query") => {
            if let Err(resp) = authorize_api_request(&server, &req).await {
                return *resp;
            }
            handle_get_promql_instant(server, query.as_deref()).await
        }

        (Method::GET, "/api/v1/query_range") => {
            if let Err(resp) = authorize_api_request(&server, &req).await {
                return *resp;
            }
            handle_get_promql_range(server, query.as_deref()).await
        }

        (Method::GET, "/api/v1/labels") => {
            if let Err(resp) = authorize_api_request(&server, &req).await {
                return *resp;
            }
            handle_get_promql_labels(server).await
        }

        (Method::GET, "/api/v1/telemetry/summary") => {
            if let Err(resp) = authorize_api_request(&server, &req).await {
                return *resp;
            }
            handle_get_telemetry_summary(server).await
        }

        (Method::GET, "/api/v1/profiles/aggregate") => {
            if let Err(resp) = authorize_api_request(&server, &req).await {
                return *resp;
            }
            let profiles = if let Some(tel_store) = server.telemetry_store.as_ref() {
                let tel = Arc::clone(tel_store);
                tokio::task::spawn_blocking(move || {
                    tel.list_feature_profiles(100).unwrap_or_default()
                })
                .await
                .unwrap_or_default()
            } else {
                Vec::new()
            };
            let agg = compute_feature_portfolio_aggregate(&profiles);
            console_json_response(StatusCode::OK, &agg)
        }

        (Method::GET, "/api/push/vapid-public-key") => {
            let pub_key = server
                .vapid_keys
                .as_ref()
                .map(|k| k.public_key_base64url())
                .unwrap_or_else(|| server.fallback_vapid_pub.clone());
            console_json_response(StatusCode::OK, &json!({ "public_key": pub_key }))
        }

        (
            Method::POST,
            "/api/actions/ack-alarm"
            | "/api/actions/approve-pr"
            | "/api/actions/destroy-fork"
            | "/api/push/subscribe"
            | "/api/v1/tests/replay"
            | "/api/v1/profiles/auto-measure"
            | "/api/v1/profiles/export-tests"
            | "/api/v1/ci/init"
            | "/api/v1/ci/optimize",
        ) => handle_post_console_action(server, &path, req).await,

        (Method::GET, "/api/v1/events") => {
            if let Err(resp) = authorize_api_request(&server, &req).await {
                return *resp;
            }
            handle_get_events(server, query.as_deref(), shutdown_rx)
        }

        (Method::GET, "/api/v1/audit") => handle_get_audit(server, req, query.as_deref()).await,

        (Method::GET, static_path) => {
            if let Some(static_resp) = try_serve_console_static_asset(static_path) {
                static_resp
            } else {
                error_response(StatusCode::NOT_FOUND, "not found")
            }
        }

        _ => error_response(StatusCode::NOT_FOUND, "not found"),
    }
}

async fn handle_get_readyz(server: Arc<ControlPlaneServer>) -> Response<ControlBody> {
    if let Some(pg) = server.postgres_store() {
        match pg.health_check().await {
            Ok(()) => json_response(
                StatusCode::OK,
                &json!({
                    "status": "ready",
                    "backend": "postgres",
                }),
            ),
            Err(err) => json_response(
                StatusCode::SERVICE_UNAVAILABLE,
                &json!({
                    "status": "not_ready",
                    "backend": "postgres",
                    "error": err.to_string(),
                }),
            ),
        }
    } else {
        let queue = Arc::clone(&server.queue);
        match tokio::task::spawn_blocking(move || queue.health_check()).await {
            Ok(Ok(())) => json_response(
                StatusCode::OK,
                &json!({
                    "status": "ready",
                    "backend": "sqlite",
                }),
            ),
            Ok(Err(err)) => json_response(
                StatusCode::SERVICE_UNAVAILABLE,
                &json!({
                    "status": "not_ready",
                    "backend": "sqlite",
                    "error": err.to_string(),
                }),
            ),
            Err(join_err) => json_response(
                StatusCode::SERVICE_UNAVAILABLE,
                &json!({
                    "status": "not_ready",
                    "backend": "sqlite",
                    "error": format!("task join error: {join_err}"),
                }),
            ),
        }
    }
}

async fn authorize_api_request(
    server: &ControlPlaneServer,
    req: &Request<Incoming>,
) -> Result<Option<AuthenticatedPrincipal>, Box<Response<ControlBody>>> {
    if let Some(jwks_v) = server.jwks_verifier() {
        let token = extract_bearer_token(req.headers().get(header::AUTHORIZATION))?;
        // Never silently fall back from JWKS failure to static HS256/OidcConfig.
        return jwks_v
            .verify_bearer_token(token)
            .await
            .map(Some)
            .map_err(|err| Box::new(error_response(StatusCode::UNAUTHORIZED, err.to_string())));
    }

    if let Some(oidc_cfg) = server.oidc_config() {
        let token = extract_bearer_token(req.headers().get(header::AUTHORIZATION))?;
        return verify_oidc_jwt(token, oidc_cfg)
            .map(Some)
            .map_err(|err| Box::new(error_response(StatusCode::UNAUTHORIZED, err.to_string())));
    }

    if let Some(expected) = server
        .config
        .agent_bearer_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return if verify_bearer_auth(Some(expected), req.headers().get(header::AUTHORIZATION)) {
            Ok(None)
        } else {
            Err(Box::new(error_response(
                StatusCode::UNAUTHORIZED,
                "missing or invalid Authorization Bearer token",
            )))
        };
    }

    let allow_loopback_unauth =
        server.allow_unauthenticated_loopback && server.bound_is_loopback.load(Ordering::Relaxed);
    if allow_loopback_unauth {
        return Ok(None);
    }

    Err(Box::new(error_response(
        StatusCode::UNAUTHORIZED,
        "authentication required on API endpoints",
    )))
}

fn extract_bearer_token(
    auth_header: Option<&header::HeaderValue>,
) -> Result<&str, Box<Response<ControlBody>>> {
    let Some(raw_auth) = auth_header.and_then(|v| v.to_str().ok()) else {
        return Err(Box::new(error_response(
            StatusCode::UNAUTHORIZED,
            "missing OIDC Authorization Bearer header",
        )));
    };
    let trimmed = raw_auth.trim();
    trimmed
        .strip_prefix("Bearer ")
        .or_else(|| trimmed.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            Box::new(error_response(
                StatusCode::UNAUTHORIZED,
                "malformed Authorization Bearer header",
            ))
        })
}

async fn handle_get_audit(
    server: Arc<ControlPlaneServer>,
    req: Request<Incoming>,
    query: Option<&str>,
) -> Response<ControlBody> {
    let principal = match authorize_api_request(&server, &req).await {
        Ok(p) => p,
        Err(resp) => return *resp,
    };

    let limit = parse_query_usize(query, "limit")
        .unwrap_or(DEFAULT_LIST_LIMIT)
        .min(MAX_LIST_LIMIT);

    if let Some(pg) = server.postgres_store() {
        if server.audit_target.is_none() || server.pg_audit_signer.is_some() {
            return match pg.list_audit_entries(limit).await {
                Ok(entries) => {
                    json_response(StatusCode::OK, &AuditListResponse { entries, principal })
                }
                Err(err) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
            };
        }
    }

    let Some((store, _)) = server.audit_target.as_ref() else {
        return json_response(
            StatusCode::OK,
            &AuditListResponse {
                entries: Vec::new(),
                principal,
            },
        );
    };

    let store_ref = Arc::clone(store);
    match tokio::task::spawn_blocking(move || store_ref.list_entries(limit)).await {
        Ok(Ok(entries)) => json_response(StatusCode::OK, &AuditListResponse { entries, principal }),
        Ok(Err(err)) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        Err(join_err) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("task join error: {join_err}"),
        ),
    }
}

async fn handle_post_github_webhook(
    server: Arc<ControlPlaneServer>,
    req: Request<Incoming>,
) -> Response<ControlBody> {
    let sig_header = req
        .headers()
        .get("x-hub-signature-256")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let github_event = req
        .headers()
        .get("x-github-event")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let delivery_header = req
        .headers()
        .get("x-github-delivery")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let body_bytes = match read_limited_body(req.into_body()).await {
        Ok(b) => b,
        Err(resp) => return *resp,
    };

    if let Some(secret) = server.config.webhook_secret.as_deref() {
        let Some(sig) = sig_header.as_deref() else {
            server
                .record_audit(
                    "github-webhook",
                    "webhook.github",
                    github_event.as_deref().unwrap_or("unknown"),
                    false,
                    json!({ "reason": "missing_signature" }),
                )
                .await;
            return error_response(
                StatusCode::UNAUTHORIZED,
                "missing X-Hub-Signature-256 header",
            );
        };
        if !verify_github_signature(secret, sig, &body_bytes) {
            server
                .record_audit(
                    "github-webhook",
                    "webhook.github",
                    github_event.as_deref().unwrap_or("unknown"),
                    false,
                    json!({ "reason": "invalid_signature" }),
                )
                .await;
            return error_response(
                StatusCode::UNAUTHORIZED,
                "invalid X-Hub-Signature-256 signature",
            );
        }
    }

    let Some(event_name) = github_event.filter(|s| !s.trim().is_empty()) else {
        return error_response(StatusCode::BAD_REQUEST, "missing X-GitHub-Event header");
    };

    if let Some(pg) = server.postgres_store() {
        match parse_github_webhook_job(&event_name, &body_bytes) {
            Ok(Some(job)) => {
                let delivery_id = delivery_header.as_deref().unwrap_or(job.job_id.as_str());
                match pg.enqueue_job_with_delivery_id(delivery_id, &job).await {
                    Ok(true) => {
                        server
                            .record_audit(
                                "github-webhook",
                                "webhook.github",
                                &job.repo,
                                true,
                                json!({
                                    "github_event": event_name,
                                    "queued": true,
                                    "job_id": job.job_id,
                                    "commit_sha": job.commit_sha,
                                }),
                            )
                            .await;
                        server.publish_event(
                            "job.enqueued",
                            format!(
                                "Queued {:?} job `{}` for {} ({})",
                                job.kind, job.job_id, job.repo, job.commit_sha
                            ),
                            json!({
                                "github_event": event_name,
                                "job_id": job.job_id,
                                "job": job,
                            }),
                        );
                        return json_response(
                            StatusCode::ACCEPTED,
                            &json!({
                                "queued": true,
                                "job": job,
                            }),
                        );
                    }
                    Ok(false) => {
                        return json_response(
                            StatusCode::OK,
                            &json!({
                                "queued": false,
                                "duplicate": true,
                                "github_event": event_name,
                            }),
                        );
                    }
                    Err(err) => {
                        return error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string());
                    }
                }
            }
            Ok(None) => {
                server
                    .record_audit(
                        "github-webhook",
                        "webhook.github",
                        &event_name,
                        true,
                        json!({
                            "github_event": event_name,
                            "queued": false,
                        }),
                    )
                    .await;
                return json_response(
                    StatusCode::OK,
                    &json!({
                        "queued": false,
                        "ignored": true,
                        "github_event": event_name,
                    }),
                );
            }
            Err(ControlError::Json(err)) => {
                return error_response(StatusCode::BAD_REQUEST, format!("invalid JSON: {err}"));
            }
            Err(ControlError::InvalidInput(msg)) => {
                return error_response(StatusCode::BAD_REQUEST, msg);
            }
            Err(err) => {
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string());
            }
        }
    }

    let queue = Arc::clone(&server.queue);
    let event_for_worker = event_name.clone();
    let delivery_for_worker = delivery_header.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        handle_github_webhook_event_with_delivery(
            &queue,
            &event_for_worker,
            delivery_for_worker.as_deref(),
            &body_bytes,
        )
    })
    .await;

    match outcome {
        Ok(Ok(WebhookIngestOutcome::Enqueued(job))) => {
            server
                .record_audit(
                    "github-webhook",
                    "webhook.github",
                    &job.repo,
                    true,
                    json!({
                        "github_event": event_name,
                        "queued": true,
                        "job_id": job.job_id,
                        "commit_sha": job.commit_sha,
                    }),
                )
                .await;
            server.publish_event(
                "job.enqueued",
                format!(
                    "Queued {:?} job `{}` for {} ({})",
                    job.kind, job.job_id, job.repo, job.commit_sha
                ),
                json!({
                    "github_event": event_name,
                    "job_id": job.job_id,
                    "job": job,
                }),
            );
            json_response(
                StatusCode::ACCEPTED,
                &json!({
                    "queued": true,
                    "job": job,
                }),
            )
        }
        Ok(Ok(WebhookIngestOutcome::Duplicate)) => json_response(
            StatusCode::OK,
            &json!({
                "queued": false,
                "duplicate": true,
                "github_event": event_name,
            }),
        ),
        Ok(Ok(WebhookIngestOutcome::Ignored)) => {
            server
                .record_audit(
                    "github-webhook",
                    "webhook.github",
                    &event_name,
                    true,
                    json!({
                        "github_event": event_name,
                        "queued": false,
                    }),
                )
                .await;
            json_response(
                StatusCode::OK,
                &json!({
                    "queued": false,
                    "ignored": true,
                    "github_event": event_name,
                }),
            )
        }
        Ok(Err(ControlError::Json(err))) => {
            error_response(StatusCode::BAD_REQUEST, format!("invalid JSON: {err}"))
        }
        Ok(Err(ControlError::InvalidInput(msg))) => error_response(StatusCode::BAD_REQUEST, msg),
        Ok(Err(err)) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        Err(join_err) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("task join error: {join_err}"),
        ),
    }
}

async fn handle_post_claim(
    server: Arc<ControlPlaneServer>,
    req: Request<Incoming>,
) -> Response<ControlBody> {
    if !verify_bearer_auth(
        server.config.agent_bearer_token.as_deref(),
        req.headers().get(header::AUTHORIZATION),
    ) {
        server
            .record_audit(
                "unauthenticated",
                "job.claim",
                "/api/v1/jobs/claim",
                false,
                json!({ "reason": "invalid_or_missing_bearer" }),
            )
            .await;
        return error_response(
            StatusCode::UNAUTHORIZED,
            "invalid or missing agent bearer token",
        );
    }

    let body_bytes = match read_limited_body(req.into_body()).await {
        Ok(b) => b,
        Err(resp) => return *resp,
    };

    let claim_req: ClaimJobRequest = match serde_json::from_slice(&body_bytes) {
        Ok(parsed) => parsed,
        Err(err) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                format!("invalid claim request JSON: {err}"),
            );
        }
    };

    if claim_req.worker_id.trim().is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "worker_id must not be empty");
    }

    let claim_res = if let Some(pg) = server.postgres_store() {
        let signer = Arc::clone(&server.job_signer);
        Ok(pg
            .claim_next_job(&claim_req.worker_id)
            .await
            .and_then(|opt| {
                opt.map(|j| sign_job_envelope(signer.as_ref(), j))
                    .transpose()
            }))
    } else {
        let queue = Arc::clone(&server.queue);
        let signer = Arc::clone(&server.job_signer);
        let worker_id = claim_req.worker_id.clone();

        tokio::task::spawn_blocking(move || match queue.claim_next(&worker_id)? {
            Some(job) => {
                let envelope = sign_job_envelope(signer.as_ref(), job)?;
                Ok::<_, ControlError>(Some(envelope))
            }
            None => Ok(None),
        })
        .await
    };

    match claim_res {
        Ok(Ok(Some(envelope))) => {
            server
                .record_audit(
                    &claim_req.worker_id,
                    "job.claim",
                    &envelope.job.job_id,
                    true,
                    json!({
                        "repo": envelope.job.repo,
                        "kind": envelope.job.kind,
                        "key_id": envelope.key_id,
                    }),
                )
                .await;
            server.publish_event(
                "job.claimed",
                format!(
                    "Worker `{}` claimed job `{}` ({})",
                    claim_req.worker_id, envelope.job.job_id, envelope.job.repo
                ),
                json!({
                    "job_id": envelope.job.job_id,
                    "worker_id": claim_req.worker_id,
                    "key_id": envelope.key_id,
                    "job": envelope.job,
                }),
            );
            json_response(StatusCode::OK, &envelope)
        }
        Ok(Ok(None)) => Response::builder()
            .status(StatusCode::NO_CONTENT)
            .body(ControlBody::Full(Full::new(Bytes::new())))
            .unwrap_or_else(|_| Response::new(ControlBody::Full(Full::new(Bytes::new())))),
        Ok(Err(ControlError::InvalidInput(msg))) => error_response(StatusCode::BAD_REQUEST, msg),
        Ok(Err(err)) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        Err(join_err) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("task join error: {join_err}"),
        ),
    }
}

async fn handle_post_complete(
    server: Arc<ControlPlaneServer>,
    req: Request<Incoming>,
) -> Response<ControlBody> {
    if !verify_bearer_auth(
        server.config.agent_bearer_token.as_deref(),
        req.headers().get(header::AUTHORIZATION),
    ) {
        server
            .record_audit(
                "unauthenticated",
                "job.complete",
                "/api/v1/jobs/complete",
                false,
                json!({ "reason": "invalid_or_missing_bearer" }),
            )
            .await;
        return error_response(
            StatusCode::UNAUTHORIZED,
            "invalid or missing agent bearer token",
        );
    }

    let body_bytes = match read_limited_body(req.into_body()).await {
        Ok(b) => b,
        Err(resp) => return *resp,
    };

    let complete_req: CompleteJobRequest = match serde_json::from_slice(&body_bytes) {
        Ok(parsed) => parsed,
        Err(err) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                format!("invalid complete request JSON: {err}"),
            );
        }
    };

    if complete_req.job_id.trim().is_empty() || complete_req.worker_id.trim().is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "job_id and worker_id must not be empty",
        );
    }

    let mut verified_receipt: Option<SignedAuditReceipt> = None;
    if let Some(summary) = complete_req.result_summary.as_ref() {
        if let Some(receipt_val) = summary.get("receipt") {
            let receipt: SignedAuditReceipt = match serde_json::from_value(receipt_val.clone()) {
                Ok(parsed) => parsed,
                Err(err) => {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        format!("malformed SignedAuditReceipt in result_summary: {err}"),
                    );
                }
            };

            let leased_job = if let Some(pg) = server.postgres_store() {
                match pg.get_job(&complete_req.job_id).await {
                    Ok(job_opt) => job_opt,
                    Err(err) => {
                        return error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string());
                    }
                }
            } else {
                let queue = Arc::clone(&server.queue);
                let job_id = complete_req.job_id.clone();
                match tokio::task::spawn_blocking(move || queue.get_job(&job_id)).await {
                    Ok(Ok(job_opt)) => job_opt,
                    Ok(Err(err)) => {
                        return error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string());
                    }
                    Err(join_err) => {
                        return error_response(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            format!("task join error: {join_err}"),
                        );
                    }
                }
            };

            if let Some(job) = leased_job.as_ref() {
                if let Err(reason) =
                    validate_submitted_receipt(&server, &receipt, job, Some(summary))
                {
                    server
                        .record_audit(
                            &complete_req.worker_id,
                            "job.complete",
                            &complete_req.job_id,
                            false,
                            json!({
                                "reason": "receipt_verification_failed",
                                "detail": reason,
                            }),
                        )
                        .await;
                    return error_response(StatusCode::BAD_REQUEST, reason);
                }
                verified_receipt = Some(receipt);
            }
        }
    }

    let complete_res = if let Some(pg) = server.postgres_store() {
        let pg_res = pg
            .complete_job(&complete_req.job_id, &complete_req.worker_id)
            .await;
        if matches!(pg_res, Ok(true)) {
            if let Some(summary) = complete_req.result_summary.clone() {
                let queue = Arc::clone(&server.queue);
                let job_id = complete_req.job_id.clone();
                let worker_id = complete_req.worker_id.clone();
                if let Err(err) = tokio::task::spawn_blocking(move || {
                    queue.record_job_result(&job_id, &worker_id, &summary)
                })
                .await
                {
                    eprintln!("fw-control: failed recording job result summary: {err}");
                }
            }
        }
        Ok(pg_res)
    } else {
        let queue = Arc::clone(&server.queue);
        let job_id = complete_req.job_id.clone();
        let worker_id = complete_req.worker_id.clone();
        let summary_opt = complete_req.result_summary.clone();

        tokio::task::spawn_blocking(move || {
            queue.complete_with_result(&job_id, &worker_id, summary_opt.as_ref())
        })
        .await
    };

    match complete_res {
        Ok(Ok(true)) => {
            if let Some(receipt) = verified_receipt {
                if let Some(pg) = server.postgres_store() {
                    if let Err(err) = pg.save_receipt(&receipt).await {
                        eprintln!("fw-control: failed saving verified receipt to Postgres: {err}");
                    }
                }
                let store = Arc::clone(&server.state_store);
                let receipt_for_store = receipt.clone();
                match tokio::task::spawn_blocking(move || store.save_receipt(&receipt_for_store))
                    .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        eprintln!("fw-control: failed saving verified receipt to SQLite: {err}");
                    }
                    Err(join_err) => {
                        eprintln!("fw-control: save_receipt task panicked: {join_err}");
                    }
                }
            }
            if let Some(summary_for_store) = complete_req.result_summary.clone() {
                if let Some(run_val) = summary_for_store.get("proof_run").cloned() {
                    let store = Arc::clone(&server.state_store);
                    match tokio::task::spawn_blocking(move || {
                        if let Ok(proof_run) = serde_json::from_value::<ProofRunSummary>(run_val) {
                            if let Err(err) = store.record_proof_run(&proof_run) {
                                eprintln!("fw-control: failed saving proof_run: {err}");
                            }
                        }
                    })
                    .await
                    {
                        Ok(()) => {}
                        Err(join_err) => {
                            eprintln!("fw-control: record_proof_run task panicked: {join_err}");
                        }
                    }
                }
            }

            server
                .record_audit(
                    &complete_req.worker_id,
                    "job.complete",
                    &complete_req.job_id,
                    true,
                    json!({
                        "worker_id": complete_req.worker_id,
                        "completed": true,
                        "has_result_summary": complete_req.result_summary.is_some(),
                    }),
                )
                .await;
            let mut event_payload = json!({
                "job_id": complete_req.job_id,
                "worker_id": complete_req.worker_id,
                "status": "succeeded",
            });
            if let Some(ref summary) = complete_req.result_summary {
                event_payload["result_summary"] = summary.clone();
            }
            server.publish_event(
                "job.completed",
                format!(
                    "Job `{}` completed by worker `{}`",
                    complete_req.job_id, complete_req.worker_id
                ),
                event_payload,
            );
            json_response(
                StatusCode::OK,
                &CompleteJobResponse {
                    job_id: complete_req.job_id,
                    worker_id: complete_req.worker_id,
                    completed: true,
                },
            )
        }
        Ok(Ok(false)) => {
            server
                .record_audit(
                    &complete_req.worker_id,
                    "job.complete",
                    &complete_req.job_id,
                    false,
                    json!({
                        "worker_id": complete_req.worker_id,
                        "completed": false,
                    }),
                )
                .await;
            json_response(
                StatusCode::CONFLICT,
                &CompleteJobResponse {
                    job_id: complete_req.job_id,
                    worker_id: complete_req.worker_id,
                    completed: false,
                },
            )
        }
        Ok(Err(err)) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        Err(join_err) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("task join error: {join_err}"),
        ),
    }
}

fn validate_submitted_receipt(
    server: &ControlPlaneServer,
    receipt: &SignedAuditReceipt,
    leased_job: &ControlJob,
    summary_opt: Option<&Value>,
) -> Result<(), String> {
    if receipt.receipt_id.trim().is_empty() {
        return Err("receipt_id must not be empty".to_string());
    }
    if receipt.envelope.signatures.is_empty() {
        return Err("receipt DSSE envelope must contain at least one signature".to_string());
    }
    if receipt.envelope.payload_type != "application/vnd.in-toto+json" {
        return Err(format!(
            "unexpected receipt DSSE payloadType `{}`",
            receipt.envelope.payload_type
        ));
    }

    let payload_bytes = BASE64_STANDARD
        .decode(receipt.envelope.payload_base64.trim())
        .map_err(|_| "invalid base64 DSSE payload in receipt".to_string())?;
    if sha256_hex(&payload_bytes) != receipt.statement_sha256 {
        return Err("receipt statement_sha256 does not match DSSE payload".to_string());
    }

    let statement: Value = serde_json::from_slice(&payload_bytes)
        .map_err(|_| "invalid JSON in receipt DSSE payload".to_string())?;
    let predicate_type = statement
        .get("predicateType")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if predicate_type != PROOF_PREDICATE_TYPE_V1 {
        return Err(format!(
            "receipt predicateType `{predicate_type}` is not `{PROOF_PREDICATE_TYPE_V1}`"
        ));
    }

    let predicate = statement
        .get("predicate")
        .and_then(Value::as_object)
        .ok_or_else(|| "receipt DSSE statement missing predicate object".to_string())?;
    let receipt_repo = predicate
        .get("repo")
        .and_then(Value::as_str)
        .ok_or_else(|| "receipt predicate missing repo".to_string())?;
    let receipt_commit = predicate
        .get("candidate_commit")
        .and_then(Value::as_str)
        .ok_or_else(|| "receipt predicate missing candidate_commit".to_string())?;

    let subjects = statement
        .get("subject")
        .and_then(Value::as_array)
        .ok_or_else(|| "receipt DSSE statement missing subject array".to_string())?;
    if subjects.len() != 1 {
        return Err("receipt DSSE statement must bind exactly one subject".to_string());
    }
    let subj = &subjects[0];
    if subj.get("name").and_then(Value::as_str) != Some(receipt_repo)
        || subj
            .get("digest")
            .and_then(|d| d.get("gitCommit"))
            .and_then(Value::as_str)
            != Some(receipt_commit)
    {
        return Err("receipt DSSE subject does not match predicate repo/commit".to_string());
    }

    if receipt_repo != leased_job.repo || receipt_commit != leased_job.commit_sha {
        return Err(format!(
            "receipt repo/commit ({receipt_repo}@{receipt_commit}) does not match leased job ({}@{})",
            leased_job.repo, leased_job.commit_sha
        ));
    }

    for sig_entry in &receipt.envelope.signatures {
        if sig_entry.keyid.trim().is_empty() {
            return Err("receipt DSSE signature keyid must not be empty".to_string());
        }
        let sig_bytes = BASE64_STANDARD
            .decode(sig_entry.sig_base64.trim())
            .map_err(|_| "invalid base64 signature in receipt DSSE envelope".to_string())?;
        if sig_bytes.len() != 64 {
            return Err("invalid Ed25519 signature length in receipt DSSE envelope".to_string());
        }
    }

    // Build list of server-known / explicitly trusted verifying keys.
    let mut candidate_keys: Vec<String> = server.trusted_receipt_pubkeys.clone();
    let mut matched_server_key = false;
    let server_keys = [
        Some((
            server.job_signer.key_id(),
            server.job_signer.public_key_hex(),
        )),
        server
            .pg_audit_signer
            .as_ref()
            .map(|s| (s.key_id(), s.public_key_hex())),
        server
            .audit_target
            .as_ref()
            .map(|(_, s)| (s.key_id(), s.public_key_hex())),
    ];
    for (kid, pk) in server_keys.into_iter().flatten() {
        if receipt.envelope.signatures.iter().any(|s| s.keyid == kid) {
            matched_server_key = true;
            if !candidate_keys.iter().any(|k| k == &pk) {
                candidate_keys.push(pk);
            }
        }
    }

    if !server.trusted_receipt_pubkeys.is_empty() || matched_server_key {
        let verified = candidate_keys
            .iter()
            .any(|pk| matches!(verify_receipt(receipt, pk), Ok(true)));
        if !verified {
            return Err(
                "receipt cryptographic signature verification failed against trusted verifying keys"
                    .to_string(),
            );
        }
    } else if let Some(pk_hex) = summary_opt
        .and_then(|s| s.get("receipt_public_key_hex"))
        .and_then(Value::as_str)
    {
        if !matches!(verify_receipt(receipt, pk_hex), Ok(true)) {
            return Err(
                "receipt cryptographic signature verification failed against declared public key"
                    .to_string(),
            );
        }
    }

    Ok(())
}

fn handle_get_events(
    server: Arc<ControlPlaneServer>,
    query: Option<&str>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Response<ControlBody> {
    let once = parse_query_bool(query, "once");

    // Subscribe BEFORE snapshotting the ring buffer while holding the ring lock so no event
    // can fall between the replay snapshot and the live broadcast subscription.
    let (mut bcast_rx, buffered) = {
        let ring = match server.recent_events.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let rx = server.event_tx.subscribe();
        let snap: Vec<ControlEvent> = ring.iter().cloned().collect();
        (rx, snap)
    };

    if once {
        let mut out = String::new();
        for ev in &buffered {
            out.push_str(&format_sse_frame(ev));
        }
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .header(header::CACHE_CONTROL, "no-cache")
            .body(ControlBody::Full(Full::new(Bytes::from(out))))
            .unwrap_or_else(|_| Response::new(ControlBody::Full(Full::new(Bytes::new()))));
    }

    let (tx, rx) = mpsc::channel::<Bytes>(128);
    tokio::spawn(async move {
        let mut last_seq = 0u64;
        for ev in buffered {
            last_seq = ev.seq;
            if tx.send(Bytes::from(format_sse_frame(&ev))).await.is_err() {
                return;
            }
        }

        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            tokio::select! {
                _ = tx.closed() => {
                    break;
                }
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                recv_res = bcast_rx.recv() => {
                    match recv_res {
                        Ok(ev) => {
                            if ev.seq <= last_seq {
                                continue;
                            }
                            last_seq = ev.seq;
                            if tx.send(Bytes::from(format_sse_frame(&ev))).await.is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    });

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .header(header::CONNECTION, "keep-alive")
        .body(ControlBody::Sse(rx))
        .unwrap_or_else(|_| Response::new(ControlBody::Full(Full::new(Bytes::new()))))
}

fn format_sse_frame(event: &ControlEvent) -> String {
    let json_line = serde_json::to_string(event).unwrap_or_else(|_| "{}".to_string());
    format!("event: forgeway\ndata: {json_line}\n\n")
}

/// Verifies an optional `Authorization: Bearer <token>` header in constant time.
///
/// Hashes both tokens with SHA-256 and compares both the fixed-width 32-byte digests and
/// the byte lengths via [`subtle::ConstantTimeEq`] so neither content nor length leaks via timing.
fn verify_bearer_auth(
    expected_token: Option<&str>,
    auth_header: Option<&header::HeaderValue>,
) -> bool {
    let Some(expected) = expected_token.map(str::trim).filter(|s| !s.is_empty()) else {
        return expected_token.is_none();
    };

    let Some(raw_header) = auth_header.and_then(|v| v.to_str().ok()) else {
        return false;
    };

    let trimmed = raw_header.trim();
    let Some(provided) = trimmed
        .strip_prefix("Bearer ")
        .or_else(|| trimmed.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };

    let expected_digest = Sha256::digest(expected.as_bytes());
    let provided_digest = Sha256::digest(provided.as_bytes());

    let digest_eq = expected_digest.as_slice().ct_eq(provided_digest.as_slice());
    let len_eq = expected.len().ct_eq(&provided.len());
    bool::from(digest_eq & len_eq)
}

async fn read_limited_body(body: Incoming) -> Result<Bytes, Box<Response<ControlBody>>> {
    match Limited::new(body, MAX_POST_BODY_BYTES).collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(err) => {
            if err.downcast_ref::<LengthLimitError>().is_some() {
                Err(Box::new(error_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!("request body exceeds {MAX_POST_BODY_BYTES} byte limit"),
                )))
            } else {
                Err(Box::new(error_response(
                    StatusCode::BAD_REQUEST,
                    format!("failed to read HTTP request body: {err}"),
                )))
            }
        }
    }
}

fn parse_query_bool(query: Option<&str>, key: &str) -> bool {
    let Some(q) = query else {
        return false;
    };
    for pair in q.split('&') {
        let mut parts = pair.splitn(2, '=');
        let k = parts.next().unwrap_or("");
        let v = parts.next().unwrap_or("");
        if k == key {
            return matches!(v.to_ascii_lowercase().as_str(), "true" | "1" | "yes");
        }
    }
    false
}

fn parse_query_usize(query: Option<&str>, key: &str) -> Option<usize> {
    let q = query?;
    for pair in q.split('&') {
        let mut parts = pair.splitn(2, '=');
        let k = parts.next().unwrap_or("");
        let v = parts.next().unwrap_or("");
        if k == key {
            if let Ok(parsed) = v.parse::<usize>() {
                return Some(parsed);
            }
        }
    }
    None
}

fn json_response<T: Serialize>(status: StatusCode, payload: &T) -> Response<ControlBody> {
    let body = serde_json::to_vec(payload)
        .map(Bytes::from)
        .unwrap_or_else(|_| Bytes::from_static(br#"{"error":"serialization failed"}"#));
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(ControlBody::Full(Full::new(body.clone())))
        .unwrap_or_else(|_| Response::new(ControlBody::Full(Full::new(body))))
}

fn error_response(status: StatusCode, message: impl Into<String>) -> Response<ControlBody> {
    json_response(status, &json!({ "error": message.into() }))
}

async fn build_dashboard_snapshot(
    server: &ControlPlaneServer,
    limit: usize,
) -> Result<DashboardSnapshot, ControlError> {
    let queued_jobs = if let Some(pg) = server.postgres_store() {
        pg.list_jobs(limit).await?
    } else {
        let queue = Arc::clone(&server.queue);
        tokio::task::spawn_blocking(move || queue.list_jobs(limit))
            .await
            .map_err(|e| ControlError::InvalidInput(format!("task join error: {e}")))??
    };

    let store = Arc::clone(&server.state_store);
    let (active_forks, recent_runs, recent_receipts) = tokio::task::spawn_blocking(move || {
        Ok::<_, ControlError>((
            store.list_forks()?,
            store.list_proof_runs(limit)?,
            store.list_receipts(limit)?,
        ))
    })
    .await
    .map_err(|e| ControlError::InvalidInput(format!("task join error: {e}")))??;

    let recent_incidents = if let Some(inc_store) = server.incident_store.as_ref() {
        let inc = Arc::clone(inc_store);
        tokio::task::spawn_blocking(move || inc.list_incidents(limit))
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    Ok(DashboardSnapshot {
        project_name: server.project_name.clone(),
        approval_mode: server.approval_mode,
        cloud: server
            .forgeway_config
            .as_ref()
            .and_then(|c| c.project.cloud),
        public_key_hex: server.public_key_hex(),
        active_forks,
        recent_runs,
        recent_receipts,
        recent_incidents,
        queued_jobs,
    })
}

async fn handle_get_snapshot(
    server: Arc<ControlPlaneServer>,
    query: Option<&str>,
) -> Response<ControlBody> {
    let limit = parse_query_usize(query, "limit")
        .unwrap_or(DEFAULT_LIST_LIMIT)
        .min(MAX_LIST_LIMIT);
    match build_dashboard_snapshot(&server, limit).await {
        Ok(snapshot) => {
            let body = serde_json::to_vec(&snapshot)
                .map(Bytes::from)
                .unwrap_or_else(|_| Bytes::from_static(br#"{"error":"serialization failed"}"#));
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::CACHE_CONTROL, "no-store")
                .header(header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY)
                .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
                .body(ControlBody::Full(Full::new(body.clone())))
                .unwrap_or_else(|_| Response::new(ControlBody::Full(Full::new(body))))
        }
        Err(err) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

async fn handle_get_extended_snapshot(
    server: Arc<ControlPlaneServer>,
    query: Option<&str>,
) -> Response<ControlBody> {
    let limit = parse_query_usize(query, "limit")
        .unwrap_or(DEFAULT_LIST_LIMIT)
        .min(MAX_LIST_LIMIT);
    let snapshot = match build_dashboard_snapshot(&server, limit).await {
        Ok(s) => s,
        Err(err) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    };
    let store = Arc::clone(&server.state_store);
    let (changelog, pr_approvals) = tokio::task::spawn_blocking(move || {
        let cl = store.list_changelog_entries(limit).unwrap_or_default();
        let approvals: Vec<ConsolePrApproval> = store
            .list_pr_approvals(limit)
            .unwrap_or_default()
            .into_iter()
            .map(ConsolePrApproval::from)
            .collect();
        (cl, approvals)
    })
    .await
    .unwrap_or_default();

    let active_alarms = if let Some(alm_store) = server.alarm_store.as_ref() {
        let alm = Arc::clone(alm_store);
        tokio::task::spawn_blocking(move || alm.list_active_alarms())
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let (feature_profiles, telemetry_summary, discovered_services) =
        if let Some(tel_store) = server.telemetry_store.as_ref() {
            let tel = Arc::clone(tel_store);
            tokio::task::spawn_blocking(move || {
                let profiles = tel.list_feature_profiles(100).unwrap_or_default();
                let summary = tel.console_summary().unwrap_or_default();
                let discovered = tel.discovered_services().unwrap_or_default();
                (profiles, summary, discovered)
            })
            .await
            .unwrap_or_else(|_| (Vec::new(), TelemetryConsoleSummary::default(), Vec::new()))
        } else {
            (Vec::new(), TelemetryConsoleSummary::default(), Vec::new())
        };

    let effective_cfg = server
        .forgeway_config
        .clone()
        .unwrap_or_else(|| ForgewayConfig::named(&server.project_name));
    let dashboards = if server.forgeway_config.is_some() || !discovered_services.is_empty() {
        generate_service_observability(&effective_cfg, &discovered_services, 0.99, 250.0).dashboards
    } else {
        Vec::new()
    };

    let push_subscriptions_count = {
        let store_count = if let Some(ps) = server.push_store.as_ref() {
            let ps_clone = Arc::clone(ps);
            tokio::task::spawn_blocking(move || ps_clone.len().unwrap_or(0))
                .await
                .unwrap_or(0)
        } else {
            0
        };
        store_count.max(server.push_registry.len())
    };

    let aws_emulator = server.repo_root.as_ref().and_then(|root| {
        load_emulator_status_file(&root.join(".forgeway").join("aws-emulator-status.json"))
    });
    let cached_aws_edge = server.repo_root.as_ref().and_then(|root| {
        load_live_aws_edge_file(&root.join(".forgeway").join("aws-edge-live.json"))
    });
    let aws_live = build_aws_live_overview_with_cached_edge(
        &effective_cfg,
        &feature_profiles,
        cached_aws_edge,
    );
    let feature_aggregate = compute_feature_portfolio_aggregate(&feature_profiles);
    let fork_topology = build_fork_topology_graph(
        &effective_cfg,
        &snapshot.active_forks,
        &telemetry_summary,
        aws_emulator.as_ref(),
        aws_live.as_ref(),
    );
    let replay_sessions = {
        let state_dir = server.repo_root.as_ref().map(|r| r.join(".forgeway"));
        let cfg_clone = effective_cfg.clone();
        let forks_clone = snapshot.active_forks.clone();
        let runs_clone = snapshot.recent_runs.clone();
        let tel_clone = server.telemetry_store.clone();
        tokio::task::spawn_blocking(move || {
            load_replay_sessions_for_console(
                state_dir.as_deref(),
                &cfg_clone,
                &forks_clone,
                &runs_clone,
                tel_clone.as_deref(),
            )
        })
        .await
        .unwrap_or_default()
    };

    let extended = ConsoleExtendedSnapshot {
        snapshot,
        active_alarms,
        dashboards,
        changelog,
        push_subscriptions_count,
        feature_profiles,
        telemetry_summary,
        aws_emulator,
        aws_live,
        feature_aggregate,
        fork_topology,
        replay_sessions,
        pr_approvals,
    };
    console_json_response(StatusCode::OK, &extended)
}

fn console_json_response<T: Serialize>(status: StatusCode, payload: &T) -> Response<ControlBody> {
    let body = serde_json::to_vec(payload)
        .map(Bytes::from)
        .unwrap_or_else(|_| Bytes::from_static(br#"{"error":"serialization failed"}"#));
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(ControlBody::Full(Full::new(body.clone())))
        .unwrap_or_else(|_| Response::new(ControlBody::Full(Full::new(body))))
}

fn console_error_response(status: StatusCode, message: impl Into<String>) -> Response<ControlBody> {
    console_json_response(status, &json!({ "error": message.into() }))
}

fn prom_api_error_response(
    status: StatusCode,
    message: impl Into<String>,
) -> Response<ControlBody> {
    console_json_response(
        status,
        &json!({
            "status": "error",
            "errorType": if status == StatusCode::BAD_REQUEST { "bad_data" } else { "internal" },
            "error": message.into(),
        }),
    )
}

fn parse_query_param_decoded(query: Option<&str>, key: &str) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        let mut parts = pair.splitn(2, '=');
        let k = parts.next().unwrap_or("");
        let v = parts.next().unwrap_or("");
        if percent_decode_form(k) == key {
            return Some(percent_decode_form(v));
        }
    }
    None
}

fn percent_decode_form(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (hi, lo) {
                    out.push(((h << 4) | l) as u8);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn handle_get_promql_instant(
    server: Arc<ControlPlaneServer>,
    query: Option<&str>,
) -> Response<ControlBody> {
    let Some(promql_query) = parse_query_param_decoded(query, "query")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return prom_api_error_response(
            StatusCode::BAD_REQUEST,
            "missing required query parameter `query`",
        );
    };
    let eval_time_ms = match parse_query_param_decoded(query, "time")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        Some(raw_ts) => match parse_prom_timestamp_ms(&raw_ts) {
            Ok(ms) => Some(ms),
            Err(err) => return prom_api_error_response(StatusCode::BAD_REQUEST, err.to_string()),
        },
        None => None,
    };

    let Some(tel_store) = server.telemetry_store.as_ref() else {
        return console_json_response(
            StatusCode::OK,
            &json!({
                "status": "success",
                "data": { "resultType": "vector", "result": [] }
            }),
        );
    };

    let store = Arc::clone(tel_store);
    match tokio::task::spawn_blocking(move || {
        evaluate_promql_instant(&store, &promql_query, eval_time_ms)
    })
    .await
    {
        Ok(Ok(res)) => console_json_response(StatusCode::OK, &res.to_prometheus_api_json()),
        Ok(Err(TelemetryError::InvalidInput(msg))) => {
            prom_api_error_response(StatusCode::BAD_REQUEST, msg)
        }
        Ok(Err(err)) => prom_api_error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        Err(join_err) => prom_api_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("promql query task panicked: {join_err}"),
        ),
    }
}

async fn handle_get_promql_range(
    server: Arc<ControlPlaneServer>,
    query: Option<&str>,
) -> Response<ControlBody> {
    let Some(promql_query) = parse_query_param_decoded(query, "query")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return prom_api_error_response(
            StatusCode::BAD_REQUEST,
            "missing required query parameter `query`",
        );
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    let end_ms = match parse_query_param_decoded(query, "end")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        Some(raw_end) => match parse_prom_timestamp_ms(&raw_end) {
            Ok(ms) => ms,
            Err(err) => return prom_api_error_response(StatusCode::BAD_REQUEST, err.to_string()),
        },
        None => now_ms,
    };
    let start_ms = match parse_query_param_decoded(query, "start")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        Some(raw_start) => match parse_prom_timestamp_ms(&raw_start) {
            Ok(ms) => ms,
            Err(err) => return prom_api_error_response(StatusCode::BAD_REQUEST, err.to_string()),
        },
        None => end_ms.saturating_sub(3_600_000),
    };
    let step_ms = match parse_query_param_decoded(query, "step")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        Some(raw_step) => match parse_prom_step_ms(&raw_step) {
            Ok(ms) => ms,
            Err(err) => return prom_api_error_response(StatusCode::BAD_REQUEST, err.to_string()),
        },
        None => 60_000,
    };

    let Some(tel_store) = server.telemetry_store.as_ref() else {
        return console_json_response(
            StatusCode::OK,
            &json!({
                "status": "success",
                "data": { "resultType": "matrix", "result": [] }
            }),
        );
    };

    let store = Arc::clone(tel_store);
    match tokio::task::spawn_blocking(move || {
        evaluate_promql_range(&store, &promql_query, start_ms, end_ms, step_ms)
    })
    .await
    {
        Ok(Ok(res)) => console_json_response(StatusCode::OK, &res.to_prometheus_api_json()),
        Ok(Err(TelemetryError::InvalidInput(msg))) => {
            prom_api_error_response(StatusCode::BAD_REQUEST, msg)
        }
        Ok(Err(err)) => prom_api_error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        Err(join_err) => prom_api_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("promql query_range task panicked: {join_err}"),
        ),
    }
}

async fn handle_get_promql_labels(server: Arc<ControlPlaneServer>) -> Response<ControlBody> {
    let Some(tel_store) = server.telemetry_store.as_ref() else {
        return console_json_response(StatusCode::OK, &json!({ "status": "success", "data": [] }));
    };
    let store = Arc::clone(tel_store);
    match tokio::task::spawn_blocking(move || list_prometheus_labels(&store)).await {
        Ok(Ok(labels)) => console_json_response(
            StatusCode::OK,
            &json!({
                "status": "success",
                "data": labels,
            }),
        ),
        Ok(Err(err)) => prom_api_error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        Err(join_err) => prom_api_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("promql labels task panicked: {join_err}"),
        ),
    }
}

async fn handle_get_telemetry_summary(server: Arc<ControlPlaneServer>) -> Response<ControlBody> {
    let Some(tel_store) = server.telemetry_store.as_ref() else {
        return console_json_response(StatusCode::OK, &TelemetryConsoleSummary::default());
    };
    let store = Arc::clone(tel_store);
    match tokio::task::spawn_blocking(move || store.console_summary()).await {
        Ok(Ok(summary)) => console_json_response(StatusCode::OK, &summary),
        Ok(Err(err)) => console_error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        Err(join_err) => console_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("telemetry summary task panicked: {join_err}"),
        ),
    }
}

use fw_protocol::is_same_origin_for_host;

fn is_allowed_loopback_origin(origin: &str, bound_addr: SocketAddr) -> bool {
    let trimmed = origin.trim().to_ascii_lowercase();
    let (default_port, rest) = if let Some(r) = trimmed.strip_prefix("http://") {
        (80u16, r)
    } else if let Some(r) = trimmed.strip_prefix("https://") {
        (443u16, r)
    } else {
        return false;
    };
    let (host_port, trail) = rest.split_once('/').unwrap_or((rest, ""));
    if !trail.is_empty() || host_port.contains('?') || host_port.contains('#') {
        return false;
    }

    let (host, port_opt): (&str, Option<&str>) =
        if let Some(after_bracket) = host_port.strip_prefix("[::1]") {
            if after_bracket.is_empty() {
                ("[::1]", None)
            } else if let Some(p) = after_bracket.strip_prefix(':') {
                ("[::1]", Some(p))
            } else {
                return false;
            }
        } else if let Some((h, p)) = host_port.rsplit_once(':') {
            (h, Some(p))
        } else {
            (host_port, None)
        };

    if !matches!(host, "localhost" | "127.0.0.1" | "[::1]") {
        return false;
    }

    let origin_port = match port_opt {
        None => default_port,
        Some(p) => {
            if p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()) {
                return false;
            }
            match p.parse::<u16>() {
                Ok(port) if port > 0 => port,
                _ => return false,
            }
        }
    };

    origin_port == bound_addr.port()
}

fn is_json_content_type(content_type: Option<&header::HeaderValue>) -> bool {
    let Some(raw) = content_type.and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let media_type = raw.split(';').next().unwrap_or("").trim();
    media_type.eq_ignore_ascii_case("application/json")
}

async fn authorize_console_mutation(
    server: &ControlPlaneServer,
    req: &Request<Incoming>,
) -> Result<(), Box<Response<ControlBody>>> {
    if server.jwks_verifier().is_some() || server.oidc_config().is_some() {
        authorize_api_request(server, req).await?;
        return Ok(());
    }
    if let Some(expected) = server
        .config
        .agent_bearer_token
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        if verify_bearer_auth(Some(expected), req.headers().get(header::AUTHORIZATION)) {
            return Ok(());
        }
        return Err(Box::new(console_error_response(
            StatusCode::UNAUTHORIZED,
            "missing or invalid bearer token",
        )));
    }
    let allow_loopback_unauth =
        server.allow_unauthenticated_loopback && server.bound_is_loopback.load(Ordering::Relaxed);
    if allow_loopback_unauth {
        Ok(())
    } else {
        Err(Box::new(console_error_response(
            StatusCode::UNAUTHORIZED,
            "authentication required on console action endpoints",
        )))
    }
}

async fn handle_post_console_action(
    server: Arc<ControlPlaneServer>,
    path: &str,
    req: Request<Incoming>,
) -> Response<ControlBody> {
    if let Some(origin_val) = req.headers().get(header::ORIGIN) {
        let bound_opt = server.bound_addr.lock().ok().and_then(|g| *g);
        let host_header = req
            .headers()
            .get(header::HOST)
            .and_then(|v| v.to_str().ok());
        let origin_ok = match (origin_val.to_str().ok(), bound_opt) {
            (Some(orig), Some(addr)) => {
                if addr.ip().is_loopback() {
                    is_allowed_loopback_origin(orig, addr)
                } else {
                    is_same_origin_for_host(orig, host_header)
                }
            }
            _ => false,
        };
        if !origin_ok {
            return console_error_response(
                StatusCode::FORBIDDEN,
                "forbidden cross-origin console request",
            );
        }
    }

    if let Err(resp) = authorize_console_mutation(&server, &req).await {
        return *resp;
    }

    if !is_json_content_type(req.headers().get(header::CONTENT_TYPE)) {
        return console_error_response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type must be application/json",
        );
    }

    let body_bytes = match read_limited_body(req.into_body()).await {
        Ok(b) => b,
        Err(resp) => return *resp,
    };

    match path {
        "/api/actions/ack-alarm" => {
            let parsed: AckAlarmRequest = match serde_json::from_slice(&body_bytes) {
                Ok(v) => v,
                Err(e) => {
                    return console_error_response(
                        StatusCode::BAD_REQUEST,
                        format!("invalid ack-alarm JSON: {e}"),
                    );
                }
            };
            if parsed.alarm_id.trim().is_empty() || parsed.actor.trim().is_empty() {
                return console_error_response(
                    StatusCode::BAD_REQUEST,
                    "alarm_id and actor must not be empty",
                );
            }
            let Some(alm_store) = server.alarm_store.as_ref() else {
                return console_error_response(
                    StatusCode::BAD_REQUEST,
                    "alarm store is not configured on this control plane",
                );
            };
            let alm_clone = Arc::clone(alm_store);
            let alarm_id = parsed.alarm_id.clone();
            let actor = parsed.actor.clone();
            match tokio::task::spawn_blocking(move || {
                AlarmEngine::new(alm_clone).acknowledge_alarm(&alarm_id, &actor)
            })
            .await
            {
                Ok(Ok(alarm)) => {
                    server
                        .record_audit(
                            &parsed.actor,
                            "alarm.ack",
                            &alarm.alarm_id,
                            true,
                            json!({ "service": alarm.service }),
                        )
                        .await;
                    server.publish_event(
                        "alarm.acknowledged",
                        format!(
                            "Alarm `{}` acknowledged by {}",
                            alarm.alarm_id, parsed.actor
                        ),
                        json!({ "alarm_id": alarm.alarm_id, "actor": parsed.actor }),
                    );
                    console_json_response(
                        StatusCode::OK,
                        &json!({
                            "acknowledged": true,
                            "alarm": alarm,
                        }),
                    )
                }
                Ok(Err(err)) => console_error_response(StatusCode::BAD_REQUEST, err.to_string()),
                Err(join_err) => console_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("ack-alarm task panicked: {join_err}"),
                ),
            }
        }
        "/api/actions/approve-pr" => {
            let parsed: ApprovePrRequest = match serde_json::from_slice(&body_bytes) {
                Ok(v) => v,
                Err(e) => {
                    return console_error_response(
                        StatusCode::BAD_REQUEST,
                        format!("invalid approve-pr JSON: {e}"),
                    );
                }
            };
            if parsed.commit_sha.trim().is_empty() || parsed.actor.trim().is_empty() {
                return console_error_response(
                    StatusCode::BAD_REQUEST,
                    "commit_sha and actor must not be empty",
                );
            }
            let resolved_repo = if parsed.repo.trim().is_empty() {
                server.project_name.clone()
            } else {
                parsed.repo.trim().to_string()
            };
            let record = PrApprovalRecord {
                repo: resolved_repo.clone(),
                pr_number: parsed.pr_number,
                commit_sha: parsed.commit_sha.clone(),
                actor_handle: parsed.actor.clone(),
                approved: parsed.approved,
                source: "console".to_string(),
                recorded_at_utc: now_utc_rfc3339(),
            };
            let store = Arc::clone(&server.state_store);
            let rec_for_store = record.clone();
            match tokio::task::spawn_blocking(move || store.record_pr_approval(&rec_for_store))
                .await
            {
                Ok(Ok(())) => {
                    let target = format!("{}#{}", record.repo, record.pr_number);
                    server
                        .record_audit(
                            &record.actor_handle,
                            if record.approved {
                                "pr.approve"
                            } else {
                                "pr.reject"
                            },
                            &target,
                            true,
                            json!({
                                "commit_sha": record.commit_sha,
                                "approved": record.approved,
                            }),
                        )
                        .await;
                    server.publish_event(
                        "pr.approval_recorded",
                        format!(
                            "PR {target} {} by {}",
                            if record.approved {
                                "approved"
                            } else {
                                "rejected"
                            },
                            record.actor_handle
                        ),
                        json!({
                            "repo": record.repo,
                            "pr_number": record.pr_number,
                            "approved": record.approved,
                        }),
                    );
                    let detail = serde_json::to_value(&record).unwrap_or_else(|_| json!({}));
                    console_json_response(
                        StatusCode::OK,
                        &json!({
                            "recorded": true,
                            "repo": resolved_repo,
                            "pr_number": parsed.pr_number,
                            "commit_sha": parsed.commit_sha,
                            "actor": parsed.actor,
                            "approved": parsed.approved,
                            "detail": detail,
                        }),
                    )
                }
                Ok(Err(err)) => console_error_response(StatusCode::BAD_REQUEST, err.to_string()),
                Err(join_err) => console_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("approve-pr task panicked: {join_err}"),
                ),
            }
        }
        "/api/actions/destroy-fork" => {
            let parsed: DestroyForkRequest = match serde_json::from_slice(&body_bytes) {
                Ok(v) => v,
                Err(e) => {
                    return console_error_response(
                        StatusCode::BAD_REQUEST,
                        format!("invalid destroy-fork JSON: {e}"),
                    );
                }
            };
            if parsed.fork_id.trim().is_empty() {
                return console_error_response(
                    StatusCode::BAD_REQUEST,
                    "fork_id must not be empty",
                );
            }
            let store = Arc::clone(&server.state_store);
            let fork_id = parsed.fork_id.clone();
            match tokio::task::spawn_blocking(move || store.remove_fork(&fork_id)).await {
                Ok(Ok(removed)) => {
                    server
                        .record_audit(
                            "console-operator",
                            "fork.destroy",
                            &parsed.fork_id,
                            true,
                            json!({ "removed": removed }),
                        )
                        .await;
                    server.publish_event(
                        "fork.destroyed",
                        format!("Fork `{}` destroyed (removed={removed})", parsed.fork_id),
                        json!({ "fork_id": parsed.fork_id, "removed": removed }),
                    );
                    console_json_response(
                        StatusCode::OK,
                        &json!({
                            "fork_id": parsed.fork_id,
                            "removed": removed,
                        }),
                    )
                }
                Ok(Err(err)) => console_error_response(StatusCode::BAD_REQUEST, err.to_string()),
                Err(join_err) => console_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("destroy-fork task panicked: {join_err}"),
                ),
            }
        }
        "/api/push/subscribe" => {
            let parsed: PushSubscriptionRequest = match serde_json::from_slice(&body_bytes) {
                Ok(v) => v,
                Err(e) => {
                    return console_error_response(
                        StatusCode::BAD_REQUEST,
                        format!("invalid push subscription JSON: {e}"),
                    );
                }
            };
            if let Err(err) = validate_push_subscription_request(&parsed) {
                return console_error_response(StatusCode::BAD_REQUEST, err.to_string());
            }
            let store_count = if let Some(ps) = server.push_store.as_ref() {
                let ps_clone = Arc::clone(ps);
                let sub_clone = parsed.clone();
                match tokio::task::spawn_blocking(move || ps_clone.upsert(&sub_clone)).await {
                    Ok(Ok(c)) => c,
                    Ok(Err(err)) => {
                        return console_error_response(StatusCode::BAD_REQUEST, err.to_string());
                    }
                    Err(join_err) => {
                        return console_error_response(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            format!("push subscribe task panicked: {join_err}"),
                        );
                    }
                }
            } else {
                0
            };
            let count = server.push_registry.upsert(parsed.clone()).max(store_count);
            server
                .record_audit(
                    "console-pwa",
                    "push.subscribe",
                    &parsed.endpoint,
                    true,
                    json!({ "push_subscriptions_count": count }),
                )
                .await;
            server.publish_event(
                "push.subscribed",
                format!("PWA Web Push subscription registered (total={count})"),
                json!({ "push_subscriptions_count": count }),
            );
            console_json_response(
                StatusCode::OK,
                &json!({
                    "subscribed": true,
                    "push_subscriptions_count": count,
                }),
            )
        }
        "/api/v1/tests/replay" => {
            let parsed: TestReplayRequest = match serde_json::from_slice(&body_bytes) {
                Ok(v) => v,
                Err(e) => {
                    return console_error_response(
                        StatusCode::BAD_REQUEST,
                        format!("invalid test replay JSON: {e}"),
                    );
                }
            };
            if parsed.test_id.trim().is_empty() && parsed.test_name.trim().is_empty() {
                return console_error_response(
                    StatusCode::BAD_REQUEST,
                    "test_id or test_name must not be empty",
                );
            }
            let effective_cfg = server
                .forgeway_config
                .clone()
                .unwrap_or_else(|| ForgewayConfig::named(&server.project_name));
            let repo_root = server.repo_root.clone();
            let state_dir = repo_root.as_ref().map(|r| r.join(".forgeway"));
            let store = Arc::clone(&server.state_store);
            let tel_clone = server.telemetry_store.clone();
            match tokio::task::spawn_blocking(move || {
                let forks = store.list_forks().unwrap_or_default();
                let runs = store.list_proof_runs(50).unwrap_or_default();
                execute_workspace_test_replay(
                    repo_root.as_deref(),
                    state_dir.as_deref(),
                    &effective_cfg,
                    &forks,
                    &runs,
                    tel_clone.as_deref(),
                    &parsed,
                )
            })
            .await
            {
                Ok(result) => {
                    server
                        .record_audit(
                            "console-operator",
                            "test.replay",
                            &result.test_id,
                            result.passed,
                            json!({
                                "test_name": result.test_name,
                                "fork_id": result.fork_id,
                                "session_id": result.session_id,
                                "passed": result.passed,
                                "duration_ms": result.duration_ms,
                                "assertions_count": result.assertions.len(),
                            }),
                        )
                        .await;
                    server.publish_event(
                        "test.replayed",
                        format!(
                            "Replayed test `{}` (passed={})",
                            result.test_name, result.passed
                        ),
                        json!({
                            "test_id": result.test_id,
                            "passed": result.passed,
                            "fork_id": result.fork_id,
                        }),
                    );
                    console_json_response(StatusCode::OK, &result)
                }
                Err(join_err) => console_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("test replay task panicked: {join_err}"),
                ),
            }
        }
        "/api/v1/profiles/auto-measure" => {
            let parsed: AutoMeasureRequest = if body_bytes.is_empty() {
                AutoMeasureRequest::default()
            } else {
                match serde_json::from_slice(&body_bytes) {
                    Ok(v) => v,
                    Err(e) => {
                        return console_error_response(
                            StatusCode::BAD_REQUEST,
                            format!("invalid auto-measure JSON: {e}"),
                        );
                    }
                }
            };
            let Some(ref root_dir) = server.repo_root else {
                return console_error_response(
                    StatusCode::BAD_REQUEST,
                    "control-plane server has no attached repository root for auto-measure",
                );
            };
            let Some(ref tel_store) = server.telemetry_store else {
                return console_error_response(
                    StatusCode::BAD_REQUEST,
                    "control-plane server has no attached telemetry store for auto-measure",
                );
            };
            let effective_cfg = server
                .forgeway_config
                .clone()
                .unwrap_or_else(|| ForgewayConfig::named(&server.project_name));
            let state_dir = root_dir.join(".forgeway");
            let signer = server
                .audit_target
                .as_ref()
                .map(|(_, s)| s)
                .unwrap_or_else(|| server.job_signer.receipt_signer());
            let alarm_eng = server
                .alarm_store
                .as_ref()
                .map(|s| AlarmEngine::new(Arc::clone(s)));
            let ctx = fw_agent::AutoMeasureContext {
                root_dir,
                state_dir: &state_dir,
                config: &effective_cfg,
                signer,
                state_store: &server.state_store,
                telemetry_store: tel_store,
                alarm_engine: alarm_eng.as_ref(),
            };
            server.publish_event(
                "auto_measure.progress",
                "Materializing ephemeral CoW forks, exploring diff, and profiling A/B workloads"
                    .to_string(),
                json!({ "stage": "forking_and_measuring" }),
            );
            match fw_agent::run_auto_measure_pipeline(&ctx, &parsed).await {
                Ok(resp) => {
                    server
                        .record_audit(
                            "console-operator",
                            "profile.auto_measure",
                            &resp.profile.profile_id,
                            true,
                            json!({
                                "feature_name": resp.profile.feature_name,
                                "baseline_ref": resp.profile.baseline_ref,
                                "candidate_ref": resp.profile.candidate_ref,
                                "verdict": resp.profile.delta.verdict,
                                "mode": resp.discovery.mode,
                                "discovered_routes": resp.discovery.discovered_routes.len(),
                                "measured_tests": resp.discovery.measured_test_targets.len(),
                            }),
                        )
                        .await;
                    server.publish_event(
                        "profile.auto_measured",
                        format!(
                            "Auto-measured `{}` ({} -> {}): {}",
                            resp.profile.feature_name,
                            resp.profile.baseline_ref,
                            resp.profile.candidate_ref,
                            resp.profile.delta.verdict
                        ),
                        json!({
                            "profile_id": resp.profile.profile_id,
                            "feature_name": resp.profile.feature_name,
                            "verdict": resp.profile.delta.verdict,
                        }),
                    );
                    console_json_response(StatusCode::OK, &resp)
                }
                Err(err) => console_error_response(StatusCode::BAD_REQUEST, err.to_string()),
            }
        }
        "/api/v1/profiles/export-tests" => {
            let parsed: ExportProfileTestsRequest = match serde_json::from_slice(&body_bytes) {
                Ok(v) => v,
                Err(e) => {
                    return console_error_response(
                        StatusCode::BAD_REQUEST,
                        format!("invalid export-tests JSON: {e}"),
                    );
                }
            };
            if parsed.profile_id.trim().is_empty() {
                return console_error_response(
                    StatusCode::BAD_REQUEST,
                    "profile_id must not be empty",
                );
            }
            let Some(ref root_dir) = server.repo_root else {
                return console_error_response(
                    StatusCode::BAD_REQUEST,
                    "control-plane server has no attached repository root for export-tests",
                );
            };
            let root_clone = root_dir.clone();
            let state_dir = root_clone.join(".forgeway");
            match tokio::task::spawn_blocking(move || {
                fw_agent::export_synthesized_profile_tests(&root_clone, &state_dir, &parsed)
            })
            .await
            {
                Ok(Ok(resp)) => {
                    server
                        .record_audit(
                            "console-operator",
                            "profile.export_tests",
                            &resp.profile_id,
                            true,
                            json!({
                                "target_dir": resp.target_dir,
                                "exported_files": resp.exported_files,
                            }),
                        )
                        .await;
                    server.publish_event(
                        "profile.tests_exported",
                        format!(
                            "Exported {} test(s) to `{}`",
                            resp.exported_files.len(),
                            resp.target_dir
                        ),
                        json!({
                            "profile_id": resp.profile_id,
                            "target_dir": resp.target_dir,
                        }),
                    );
                    console_json_response(StatusCode::OK, &resp)
                }
                Ok(Err(err)) => console_error_response(StatusCode::BAD_REQUEST, err.to_string()),
                Err(join_err) => console_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("export-tests task panicked: {join_err}"),
                ),
            }
        }
        "/api/v1/ci/init" => {
            let parsed: CiInitRequest = if body_bytes.is_empty() {
                CiInitRequest::default()
            } else {
                match serde_json::from_slice(&body_bytes) {
                    Ok(v) => v,
                    Err(e) => {
                        return console_error_response(
                            StatusCode::BAD_REQUEST,
                            format!("invalid ci-init JSON: {e}"),
                        );
                    }
                }
            };
            let Some(ref root_dir) = server.repo_root else {
                return console_error_response(
                    StatusCode::BAD_REQUEST,
                    "control-plane server has no attached repository root for ci-init",
                );
            };
            let root_clone = root_dir.clone();
            let effective_cfg = server
                .forgeway_config
                .clone()
                .unwrap_or_else(|| ForgewayConfig::named(&server.project_name));
            match tokio::task::spawn_blocking(move || {
                init_ci_workflow(&root_clone, &effective_cfg, &parsed)
            })
            .await
            {
                Ok(Ok(resp)) => {
                    server
                        .record_audit(
                            "console-operator",
                            "ci.init",
                            &resp.workflow_path,
                            true,
                            json!({
                                "language": resp.detected_language,
                                "written": resp.written,
                            }),
                        )
                        .await;
                    server.publish_event(
                        "ci.initialized",
                        format!("Initialized CI workflow `{}`", resp.workflow_path),
                        json!({ "workflow_path": resp.workflow_path, "written": resp.written }),
                    );
                    console_json_response(StatusCode::OK, &resp)
                }
                Ok(Err(err)) => console_error_response(StatusCode::BAD_REQUEST, err.to_string()),
                Err(join_err) => console_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("ci-init task panicked: {join_err}"),
                ),
            }
        }
        "/api/v1/ci/optimize" => {
            let parsed: CiOptimizationRequest = if body_bytes.is_empty() {
                CiOptimizationRequest::default()
            } else {
                match serde_json::from_slice(&body_bytes) {
                    Ok(v) => v,
                    Err(e) => {
                        return console_error_response(
                            StatusCode::BAD_REQUEST,
                            format!("invalid ci-optimize JSON: {e}"),
                        );
                    }
                }
            };
            let Some(ref root_dir) = server.repo_root else {
                return console_error_response(
                    StatusCode::BAD_REQUEST,
                    "control-plane server has no attached repository root for ci-optimize",
                );
            };
            let root_clone = root_dir.clone();
            let effective_cfg = server
                .forgeway_config
                .clone()
                .unwrap_or_else(|| ForgewayConfig::named(&server.project_name));
            match tokio::task::spawn_blocking(move || {
                optimize_ci_pipeline(&root_clone, &effective_cfg, &parsed)
            })
            .await
            {
                Ok(Ok(resp)) => {
                    server
                        .record_audit(
                            "console-operator",
                            "ci.optimize",
                            &resp.source_workflow_path,
                            true,
                            json!({
                                "report_id": resp.report_id,
                                "speedup_factor": resp.speedup_factor,
                                "verified_empirically": resp.verified_empirically,
                                "preserved_test_count": resp.preserved_test_count,
                            }),
                        )
                        .await;
                    server.publish_event(
                        "ci.optimized",
                        format!(
                            "Optimized CI pipeline `{}` ({:.2}x speedup)",
                            resp.source_workflow_path, resp.speedup_factor
                        ),
                        json!({
                            "report_id": resp.report_id,
                            "speedup_factor": resp.speedup_factor,
                        }),
                    );
                    console_json_response(StatusCode::OK, &resp)
                }
                Ok(Err(err)) => console_error_response(StatusCode::BAD_REQUEST, err.to_string()),
                Err(join_err) => console_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("ci-optimize task panicked: {join_err}"),
                ),
            }
        }
        _ => console_error_response(StatusCode::NOT_FOUND, "not found"),
    }
}

async fn handle_get_profiles(
    server: Arc<ControlPlaneServer>,
    query: Option<&str>,
) -> Response<ControlBody> {
    let limit = parse_query_usize(query, "limit")
        .unwrap_or(20)
        .min(MAX_LIST_LIMIT);
    let profiles = if let Some(tel_store) = server.telemetry_store.as_ref() {
        let tel = Arc::clone(tel_store);
        match tokio::task::spawn_blocking(move || tel.list_feature_profiles(limit)).await {
            Ok(Ok(p)) => p,
            Ok(Err(err)) => {
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
            }
            Err(join_err) => {
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("profiles task panicked: {join_err}"),
                );
            }
        }
    } else {
        Vec::new()
    };

    let body = serde_json::to_vec(&json!({ "profiles": profiles }))
        .map(Bytes::from)
        .unwrap_or_else(|_| Bytes::from_static(br#"{"error":"serialization failed"}"#));
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(ControlBody::Full(Full::new(body.clone())))
        .unwrap_or_else(|_| Response::new(ControlBody::Full(Full::new(body))))
}

fn normalize_embedded_asset_key(path: &str) -> Option<&str> {
    if path == "/" || path == "/index.html" {
        return Some("index.html");
    }
    let rel = path.strip_prefix('/')?;
    if rel.is_empty() || rel.contains("..") || rel.contains('\\') {
        return None;
    }
    Some(rel)
}

fn content_type_for_asset_path(rel_path: &str) -> String {
    if rel_path.ends_with(".html") {
        "text/html; charset=utf-8".to_string()
    } else if rel_path.ends_with(".webmanifest") {
        "application/manifest+json; charset=utf-8".to_string()
    } else if rel_path.ends_with(".js") || rel_path.ends_with(".mjs") {
        "text/javascript; charset=utf-8".to_string()
    } else if rel_path.ends_with(".css") {
        "text/css; charset=utf-8".to_string()
    } else if rel_path.ends_with(".svg") {
        "image/svg+xml; charset=utf-8".to_string()
    } else if rel_path.ends_with(".json") {
        "application/json; charset=utf-8".to_string()
    } else {
        mime_guess::from_path(rel_path)
            .first_or_octet_stream()
            .essence_str()
            .to_string()
    }
}

fn cache_control_for_asset_path(rel_path: &str) -> &'static str {
    if rel_path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else if rel_path == "icon.svg" {
        "public, max-age=3600"
    } else {
        "no-cache"
    }
}

fn static_asset_response(
    content_type: &str,
    cache_control: &'static str,
    body: Bytes,
) -> Response<ControlBody> {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, cache_control)
        .header(header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(ControlBody::Full(Full::new(body.clone())))
        .unwrap_or_else(|_| Response::new(ControlBody::Full(Full::new(body))))
}

fn try_serve_console_static_asset(path: &str) -> Option<Response<ControlBody>> {
    if let Some(rel_path) = normalize_embedded_asset_key(path) {
        if let Some(file) = ConsoleDistAssets::get(rel_path) {
            let content_type = content_type_for_asset_path(rel_path);
            let cache_control = cache_control_for_asset_path(rel_path);
            return Some(static_asset_response(
                &content_type,
                cache_control,
                Bytes::copy_from_slice(file.data.as_ref()),
            ));
        }
    }

    match path {
        "/" | "/index.html" => Some(static_asset_response(
            "text/html; charset=utf-8",
            "no-cache",
            Bytes::from_static(INDEX_HTML.as_bytes()),
        )),
        "/manifest.webmanifest" => Some(static_asset_response(
            "application/manifest+json; charset=utf-8",
            "no-cache",
            Bytes::from_static(MANIFEST_JSON.as_bytes()),
        )),
        "/sw.js" => Some(static_asset_response(
            "text/javascript; charset=utf-8",
            "no-cache",
            Bytes::from_static(SERVICE_WORKER_JS.as_bytes()),
        )),
        "/icon.svg" => Some(static_asset_response(
            "image/svg+xml; charset=utf-8",
            "public, max-age=3600",
            Bytes::from_static(ICON_SVG.as_bytes()),
        )),
        _ => None,
    }
}
