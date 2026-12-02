//! Async Hyper HTTP/1.1 control-plane server and real-time Server-Sent Events (`/api/v1/events`)
//! stream for GitHub webhooks, signed VPC runner job claims, state inspection, and live telemetry.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use bytes::Bytes;
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Body, Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_forge_mcp::StateStore;
use mf_protocol::{
    now_utc_rfc3339, ControlEvent, ControlJob, ForkHandle, ProofRunSummary, SignedAuditReceipt,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};

use crate::envelope::{sign_job_envelope, ClusterJobSigner};
use crate::error::ControlError;
use crate::github_webhook::{
    handle_github_webhook_event, parse_github_webhook_job, verify_github_signature,
};
use crate::oidc_audit::{
    build_openapi_v3_1_spec, verify_oidc_jwt, ActionAuditStore, AuditSurface,
    AuthenticatedPrincipal, OidcConfig, OidcJwksVerifier, SignedActionAuditEntry,
};
use crate::pg_store::PostgresControlStore;
use crate::queue::JobQueue;
use mf_gate::ReceiptSigner;

/// Maximum permitted HTTP POST request body size (16 MiB).
pub const MAX_POST_BODY_BYTES: usize = 16 * 1024 * 1024;

const EVENT_RING_CAPACITY: usize = 256;
const EVENT_BROADCAST_CAPACITY: usize = 256;
const DEFAULT_LIST_LIMIT: usize = 100;
const MAX_LIST_LIMIT: usize = 1_000;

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
    insecure_no_auth: bool,
    oidc_config: Option<OidcConfig>,
    jwks_verifier: Option<Arc<OidcJwksVerifier>>,
    pg_store: Option<Arc<PostgresControlStore>>,
    pg_audit_signer: Option<ReceiptSigner>,
    audit_target: Option<(Arc<ActionAuditStore>, ReceiptSigner)>,
    event_seq: AtomicU64,
    recent_events: Mutex<VecDeque<ControlEvent>>,
    event_tx: broadcast::Sender<ControlEvent>,
}

impl std::fmt::Debug for ControlPlaneServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlPlaneServer")
            .field("public_key_hex", &self.job_signer.public_key_hex())
            .field("config", &self.config)
            .field("insecure_no_auth", &self.insecure_no_auth)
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
            insecure_no_auth: false,
            oidc_config: None,
            jwks_verifier: None,
            pg_store: None,
            pg_audit_signer: None,
            audit_target: None,
            event_seq: AtomicU64::new(1),
            recent_events: Mutex::new(VecDeque::with_capacity(EVENT_RING_CAPACITY)),
            event_tx,
        }
    }

    /// Explicitly opts into running without a webhook secret or agent bearer token (`--insecure-no-auth`).
    pub fn with_insecure_no_auth(mut self, allow: bool) -> Self {
        self.insecure_no_auth = allow;
        self
    }

    /// Returns `true` if unauthenticated startup (`--insecure-no-auth`) was explicitly enabled.
    pub fn insecure_no_auth(&self) -> bool {
        self.insecure_no_auth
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
            let _ = store.record_signed_action(
                signer,
                AuditSurface::ControlPlane,
                actor,
                action,
                target,
                allowed,
                &detail,
            );
        }
        if let Some(pg) = &self.pg_store {
            let signer_opt = self
                .pg_audit_signer
                .as_ref()
                .or_else(|| self.audit_target.as_ref().map(|(_, s)| s));
            if let Some(signer) = signer_opt {
                let _ = pg
                    .record_signed_action(
                        signer,
                        AuditSurface::ControlPlane,
                        actor,
                        action,
                        target,
                        allowed,
                        &detail,
                    )
                    .await;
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

    /// Binds `bind_addr` and starts the async Hyper HTTP/1.1 control-plane & SSE server.
    pub async fn start_http_server(
        self: Arc<Self>,
        bind_addr: SocketAddr,
    ) -> Result<ControlServerHandle, ControlError> {
        if !self.insecure_no_auth {
            let has_webhook_secret = self
                .config
                .webhook_secret
                .as_deref()
                .is_some_and(|s| s.iter().any(|b| !b.is_ascii_whitespace()));
            let has_agent_token = self
                .config
                .agent_bearer_token
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
            if !has_webhook_secret || !has_agent_token {
                return Err(ControlError::InvalidInput(
                    "control plane requires both non-empty webhook_secret and agent_bearer_token unless --insecure-no-auth is set".to_string(),
                ));
            }
        }

        let listener = TcpListener::bind(bind_addr).await?;
        let local_addr = listener.local_addr()?;

        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let (conn_shutdown_tx, conn_shutdown_rx) = watch::channel(false);

        let join_handle = tokio::spawn(async move {
            let mut conn_tasks = JoinSet::new();

            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => {
                        let _ = conn_shutdown_tx.send(true);
                        break;
                    }
                    accept_res = listener.accept() => {
                        let Ok((stream, _peer)) = accept_res else {
                            continue;
                        };
                        let _ = stream.set_nodelay(true);
                        let io = TokioIo::new(stream);
                        let server = Arc::clone(&self);
                        let mut watch_rx = conn_shutdown_rx.clone();
                        let svc_shutdown_rx = conn_shutdown_rx.clone();

                        conn_tasks.spawn(async move {
                            let svc = service_fn(move |req: Request<Incoming>| {
                                let server = Arc::clone(&server);
                                let shutdown_rx = svc_shutdown_rx.clone();
                                async move {
                                    Ok::<_, Infallible>(
                                        handle_http_request(server, req, shutdown_rx).await,
                                    )
                                }
                            });

                            let conn = http1::Builder::new().serve_connection(io, svc);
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

    if !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS) {
        if let Some(origin_val) = req.headers().get(header::ORIGIN) {
            if !origin_val.to_str().is_ok_and(is_allowed_loopback_origin) {
                return error_response(
                    StatusCode::FORBIDDEN,
                    "forbidden cross-origin state-changing request",
                );
            }
        }
    }

    match (method, path.as_str()) {
        (Method::GET, "/healthz") => json_response(
            StatusCode::OK,
            &json!({
                "status": "ok",
                "service": "mf-control",
                "public_key_hex": server.public_key_hex(),
            }),
        ),

        (Method::GET, "/openapi.json") => json_response(StatusCode::OK, &build_openapi_v3_1_spec()),

        (Method::POST, "/webhooks/github") => handle_post_github_webhook(server, req).await,

        (Method::GET, "/api/v1/jobs") => {
            if !verify_read_endpoint_auth(&server, req.headers()).await {
                return error_response(
                    StatusCode::UNAUTHORIZED,
                    "missing or invalid Authorization Bearer token",
                );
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
            if !verify_read_endpoint_auth(&server, req.headers()).await {
                return error_response(
                    StatusCode::UNAUTHORIZED,
                    "missing or invalid Authorization Bearer token",
                );
            }
            let limit = parse_query_usize(query.as_deref(), "limit")
                .unwrap_or(DEFAULT_LIST_LIMIT)
                .min(MAX_LIST_LIMIT);
            let store = Arc::clone(&server.state_store);
            let res = tokio::task::spawn_blocking(
                move || -> Result<ControlStateResponse, ControlError> {
                    let active_forks = store.list_forks()?;
                    let proof_runs = store.list_proof_runs(limit)?;
                    let audit_receipts = store.list_receipts(limit)?;
                    Ok(ControlStateResponse {
                        active_forks,
                        proof_runs,
                        audit_receipts,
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

        (Method::GET, "/api/v1/events") => {
            if !verify_read_endpoint_auth(&server, req.headers()).await {
                return error_response(
                    StatusCode::UNAUTHORIZED,
                    "missing or invalid Authorization Bearer token",
                );
            }
            handle_get_events(server, query.as_deref(), shutdown_rx)
        }

        (Method::GET, "/api/v1/audit") => handle_get_audit(server, req, query.as_deref()).await,

        _ => error_response(StatusCode::NOT_FOUND, "not found"),
    }
}

async fn verify_server_oidc_token(
    server: &ControlPlaneServer,
    token: &str,
) -> Result<AuthenticatedPrincipal, ControlError> {
    match (server.jwks_verifier(), server.oidc_config()) {
        (Some(jwks_v), Some(oidc_cfg)) => match jwks_v.verify_bearer_token(token).await {
            Ok(p) => Ok(p),
            Err(_) => verify_oidc_jwt(token, oidc_cfg),
        },
        (Some(jwks_v), None) => jwks_v.verify_bearer_token(token).await,
        (None, Some(oidc_cfg)) => verify_oidc_jwt(token, oidc_cfg),
        (None, None) => Err(ControlError::Unauthorized(
            "OIDC verifier is not configured".to_string(),
        )),
    }
}

async fn verify_read_endpoint_auth(
    server: &ControlPlaneServer,
    headers: &http::HeaderMap,
) -> bool {
    if verify_bearer_auth(
        server.config.agent_bearer_token.as_deref(),
        headers.get(header::AUTHORIZATION),
        server.insecure_no_auth,
    ) {
        return true;
    }
    if server.jwks_verifier().is_some() || server.oidc_config().is_some() {
        if let Some(token) = extract_bearer_token(headers.get(header::AUTHORIZATION)) {
            if verify_server_oidc_token(server, token).await.is_ok() {
                return true;
            }
        }
    }
    false
}

async fn handle_get_audit(
    server: Arc<ControlPlaneServer>,
    req: Request<Incoming>,
    query: Option<&str>,
) -> Response<ControlBody> {
    let oidc_configured = server.jwks_verifier().is_some() || server.oidc_config().is_some();
    let principal = if oidc_configured {
        let Some(raw_auth) = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
        else {
            return error_response(
                StatusCode::UNAUTHORIZED,
                "missing OIDC Authorization Bearer header",
            );
        };
        let trimmed = raw_auth.trim();
        let Some(token) = trimmed
            .strip_prefix("Bearer ")
            .or_else(|| trimmed.strip_prefix("bearer "))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return error_response(
                StatusCode::UNAUTHORIZED,
                "malformed Authorization Bearer header",
            );
        };

        match verify_server_oidc_token(&server, token).await {
            Ok(p) => Some(p),
            Err(err) => return error_response(StatusCode::UNAUTHORIZED, err.to_string()),
        }
    } else {
        if !verify_bearer_auth(
            server.config.agent_bearer_token.as_deref(),
            req.headers().get(header::AUTHORIZATION),
            server.insecure_no_auth,
        ) {
            return error_response(
                StatusCode::UNAUTHORIZED,
                "missing or invalid Authorization Bearer token",
            );
        }
        None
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
        Err(resp) => return resp,
    };

    let configured_secret = server
        .config
        .webhook_secret
        .as_deref()
        .filter(|s| s.iter().any(|b| !b.is_ascii_whitespace()));
    match configured_secret {
        Some(secret) => {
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
        None if server.insecure_no_auth => {}
        None => {
            server
                .record_audit(
                    "github-webhook",
                    "webhook.github",
                    github_event.as_deref().unwrap_or("unknown"),
                    false,
                    json!({ "reason": "unconfigured_webhook_secret" }),
                )
                .await;
            return error_response(
                StatusCode::UNAUTHORIZED,
                "webhook secret is not configured",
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
    let outcome = tokio::task::spawn_blocking(move || {
        handle_github_webhook_event(&queue, &event_for_worker, &body_bytes)
    })
    .await;

    match outcome {
        Ok(Ok(Some(job))) => {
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
        Ok(Ok(None)) => {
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
        server.insecure_no_auth,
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
        Err(resp) => return resp,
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
        server.insecure_no_auth,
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
        Err(resp) => return resp,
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

    let complete_res = if let Some(pg) = server.postgres_store() {
        Ok(pg
            .complete_job(&complete_req.job_id, &complete_req.worker_id)
            .await)
    } else {
        let queue = Arc::clone(&server.queue);
        let job_id = complete_req.job_id.clone();
        let worker_id = complete_req.worker_id.clone();

        tokio::task::spawn_blocking(move || queue.complete(&job_id, &worker_id)).await
    };

    match complete_res {
        Ok(Ok(true)) => {
            server
                .record_audit(
                    &complete_req.worker_id,
                    "job.complete",
                    &complete_req.job_id,
                    true,
                    json!({
                        "worker_id": complete_req.worker_id,
                        "completed": true,
                    }),
                )
                .await;
            server.publish_event(
                "job.completed",
                format!(
                    "Job `{}` completed by worker `{}`",
                    complete_req.job_id, complete_req.worker_id
                ),
                json!({
                    "job_id": complete_req.job_id,
                    "worker_id": complete_req.worker_id,
                    "status": "succeeded",
                }),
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
    format!("event: makefast\ndata: {json_line}\n\n")
}

fn extract_bearer_token(auth_header: Option<&header::HeaderValue>) -> Option<&str> {
    let raw_header = auth_header?.to_str().ok()?;
    let trimmed = raw_header.trim();
    trimmed
        .strip_prefix("Bearer ")
        .or_else(|| trimmed.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn is_allowed_loopback_origin(origin: &str) -> bool {
    let trimmed = origin.trim().to_ascii_lowercase();
    let Some(rest) = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
    else {
        return false;
    };
    let (host_port, trail) = rest.split_once('/').unwrap_or((rest, ""));
    if !trail.is_empty() {
        return false;
    }
    let valid_port = |p: &str| {
        !p.is_empty()
            && p.chars().all(|c| c.is_ascii_digit())
            && p.parse::<u16>().is_ok_and(|port| port > 0)
    };
    host_port == "localhost"
        || host_port.strip_prefix("localhost:").is_some_and(valid_port)
        || host_port == "127.0.0.1"
        || host_port.strip_prefix("127.0.0.1:").is_some_and(valid_port)
        || host_port == "[::1]"
        || host_port.strip_prefix("[::1]:").is_some_and(valid_port)
}

/// Verifies an `Authorization: Bearer <token>` header in constant time.
///
/// Fails closed when `expected_token` is `None` or empty unless `insecure_no_auth` is `true`.
/// Hashes both tokens with SHA-256 and compares both the fixed-width 32-byte digests and
/// the byte lengths via [`subtle::ConstantTimeEq`] so neither content nor length leaks via timing.
fn verify_bearer_auth(
    expected_token: Option<&str>,
    auth_header: Option<&header::HeaderValue>,
    insecure_no_auth: bool,
) -> bool {
    let Some(expected) = expected_token.map(str::trim).filter(|s| !s.is_empty()) else {
        return insecure_no_auth;
    };

    let Some(provided) = extract_bearer_token(auth_header) else {
        return false;
    };

    let expected_digest = Sha256::digest(expected.as_bytes());
    let provided_digest = Sha256::digest(provided.as_bytes());

    let digest_eq = expected_digest.as_slice().ct_eq(provided_digest.as_slice());
    let len_eq = expected.len().ct_eq(&provided.len());
    bool::from(digest_eq & len_eq)
}

async fn read_limited_body(body: Incoming) -> Result<Bytes, Response<ControlBody>> {
    match Limited::new(body, MAX_POST_BODY_BYTES).collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(err) => {
            if err.downcast_ref::<LengthLimitError>().is_some() {
                Err(error_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!("request body exceeds {MAX_POST_BODY_BYTES} byte limit"),
                ))
            } else {
                Err(error_response(
                    StatusCode::BAD_REQUEST,
                    format!("failed to read HTTP request body: {err}"),
                ))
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
