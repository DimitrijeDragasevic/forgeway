//! Progressive canary rollout SLO analyzer and `Argo Rollouts` `provider.web` +
//! `KEDA` HTTP query endpoint (`/api/v1/slo-query`).

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use fw_protocol::{CanaryDecisionKind, CanarySloEvaluation};
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch, Semaphore};
use tokio::task::{JoinHandle, JoinSet};

use crate::error::RolloutError;

const FLOAT_EPSILON: f64 = 1e-12;
const MAX_SLO_CONCURRENT_CONNS: usize = 256;
const SLO_HEADER_READ_TIMEOUT: Duration = Duration::from_secs(15);

/// Observed telemetry window comparing baseline and canary pods at a progressive rollout step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanaryTelemetryWindow {
    pub service: String,
    pub step_weight_pct: u8,
    pub sample_count: u64,
    pub min_required_samples: u64,
    pub baseline_error_rate: f64,
    pub canary_error_rate: f64,
    pub max_error_rate_delta: f64,
    pub baseline_p99_ms: f64,
    pub canary_p99_ms: f64,
    pub max_p99_ratio: f64,
}

/// JSON payload returned by `GET /api/v1/slo-query?service=<svc>` for `Argo Rollouts`
/// `AnalysisTemplate` `provider.web` (`jsonPath: "{$.ok}"`) and `KEDA` HTTP metric scalers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SloQueryResponse {
    pub ok: bool,
    pub promote: bool,
    pub rollback: bool,
    pub evaluation: CanarySloEvaluation,
}

/// Evaluates a [`CanaryTelemetryWindow`] into a deterministic [`CanarySloEvaluation`].
///
/// Decision rules (fail-closed):
/// 1. If `max_error_rate_delta` is non-finite or `< 0.0`, or `max_p99_ratio` is non-finite or
///    `<= 0.0` -> [`CanaryDecisionKind::Rollback`] (invalid thresholds never promote).
/// 2. If `sample_count < min_required_samples` -> [`CanaryDecisionKind::Hold`].
/// 3. If any observed metric is non-finite or `< 0.0`, or
///    `canary_error_rate - baseline_error_rate > max_error_rate_delta` ->
///    [`CanaryDecisionKind::Rollback`].
/// 4. If `baseline_p99_ms <= 0.0` -> [`CanaryDecisionKind::Hold`] (cannot safely compute p99
///    latency ratio; fails closed instead of promoting).
/// 5. If `canary_p99_ms / baseline_p99_ms > max_p99_ratio` -> [`CanaryDecisionKind::Rollback`].
/// 6. Otherwise -> [`CanaryDecisionKind::Promote`].
pub fn evaluate_canary_slo(window: &CanaryTelemetryWindow) -> CanarySloEvaluation {
    if !window.max_error_rate_delta.is_finite()
        || window.max_error_rate_delta < 0.0
        || !window.max_p99_ratio.is_finite()
        || window.max_p99_ratio <= 0.0
    {
        return CanarySloEvaluation {
            service: window.service.clone(),
            step_weight_pct: window.step_weight_pct,
            baseline_error_rate: window.baseline_error_rate,
            canary_error_rate: window.canary_error_rate,
            baseline_p99_ms: window.baseline_p99_ms,
            canary_p99_ms: window.canary_p99_ms,
            decision: CanaryDecisionKind::Rollback,
            reason: format!(
                "invalid SLO thresholds at {}% canary weight (max_error_rate_delta={}, max_p99_ratio={}); failing closed",
                window.step_weight_pct, window.max_error_rate_delta, window.max_p99_ratio
            ),
        };
    }

    if window.sample_count < window.min_required_samples {
        return CanarySloEvaluation {
            service: window.service.clone(),
            step_weight_pct: window.step_weight_pct,
            baseline_error_rate: window.baseline_error_rate,
            canary_error_rate: window.canary_error_rate,
            baseline_p99_ms: window.baseline_p99_ms,
            canary_p99_ms: window.canary_p99_ms,
            decision: CanaryDecisionKind::Hold,
            reason: format!(
                "insufficient traffic samples ({} < {} required) at {}% canary weight",
                window.sample_count, window.min_required_samples, window.step_weight_pct
            ),
        };
    }

    let error_delta = window.canary_error_rate - window.baseline_error_rate;
    let error_breached = !window.canary_error_rate.is_finite()
        || !window.baseline_error_rate.is_finite()
        || window.canary_error_rate < 0.0
        || window.baseline_error_rate < 0.0
        || (error_delta - window.max_error_rate_delta) > FLOAT_EPSILON;

    let p99_invalid = !window.canary_p99_ms.is_finite()
        || !window.baseline_p99_ms.is_finite()
        || window.canary_p99_ms < 0.0
        || window.baseline_p99_ms < 0.0;

    let p99_ratio = if !p99_invalid && window.baseline_p99_ms > 0.0 {
        Some(window.canary_p99_ms / window.baseline_p99_ms)
    } else {
        None
    };
    let p99_breached = p99_invalid
        || p99_ratio.is_some_and(|ratio| (ratio - window.max_p99_ratio) > FLOAT_EPSILON);

    if error_breached || p99_breached {
        let mut breaches = Vec::new();
        if error_breached {
            breaches.push(format!(
                "error rate delta {:.4} ({:.4} vs baseline {:.4}) exceeds max {:.4}",
                error_delta,
                window.canary_error_rate,
                window.baseline_error_rate,
                window.max_error_rate_delta
            ));
        }
        if p99_breached {
            let ratio_val = p99_ratio.unwrap_or(f64::INFINITY);
            breaches.push(format!(
                "p99 latency ratio {:.3}x ({:.2}ms vs baseline {:.2}ms) exceeds max {:.3}x",
                ratio_val, window.canary_p99_ms, window.baseline_p99_ms, window.max_p99_ratio
            ));
        }
        return CanarySloEvaluation {
            service: window.service.clone(),
            step_weight_pct: window.step_weight_pct,
            baseline_error_rate: window.baseline_error_rate,
            canary_error_rate: window.canary_error_rate,
            baseline_p99_ms: window.baseline_p99_ms,
            canary_p99_ms: window.canary_p99_ms,
            decision: CanaryDecisionKind::Rollback,
            reason: format!(
                "SLO breach at {}% canary weight: {}",
                window.step_weight_pct,
                breaches.join("; ")
            ),
        };
    }

    if window.baseline_p99_ms <= 0.0 {
        return CanarySloEvaluation {
            service: window.service.clone(),
            step_weight_pct: window.step_weight_pct,
            baseline_error_rate: window.baseline_error_rate,
            canary_error_rate: window.canary_error_rate,
            baseline_p99_ms: window.baseline_p99_ms,
            canary_p99_ms: window.canary_p99_ms,
            decision: CanaryDecisionKind::Hold,
            reason: format!(
                "missing or non-positive baseline p99 latency ({:.2}ms) at {}% canary weight; holding promotion",
                window.baseline_p99_ms, window.step_weight_pct
            ),
        };
    }

    let ratio_desc = p99_ratio
        .map(|r| format!("{r:.3}x"))
        .unwrap_or_else(|| "n/a".to_string());

    CanarySloEvaluation {
        service: window.service.clone(),
        step_weight_pct: window.step_weight_pct,
        baseline_error_rate: window.baseline_error_rate,
        canary_error_rate: window.canary_error_rate,
        baseline_p99_ms: window.baseline_p99_ms,
        canary_p99_ms: window.canary_p99_ms,
        decision: CanaryDecisionKind::Promote,
        reason: format!(
            "SLO healthy across {} samples at {}% weight (error delta {:+.4}, p99 ratio {})",
            window.sample_count, window.step_weight_pct, error_delta, ratio_desc
        ),
    }
}

/// Handle to a running SLO webhook HTTP server started via [`start_slo_webhook_server`].
pub struct SloServerHandle {
    pub local_addr: SocketAddr,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for SloServerHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SloServerHandle")
            .field("local_addr", &self.local_addr)
            .finish_non_exhaustive()
    }
}

impl SloServerHandle {
    /// Returns the bound local socket address (useful when binding `127.0.0.1:0`).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Gracefully stops the listener and awaits all active connection tasks.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.await;
        }
    }
}

impl Drop for SloServerHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

/// Live telemetry provider supplying [`CanaryTelemetryWindow`] snapshots on demand for
/// `GET /api/v1/slo-query?service=<svc>`.
///
/// Enables [`start_slo_webhook_server_with_telemetry`] and [`SloWebhookServer`] to evaluate
/// live `TelemetryStore` metrics, dynamic callbacks, or static snapshot maps interchangeably.
pub trait SloTelemetryProvider: Send + Sync + 'static {
    fn telemetry_window(
        &self,
        service: &str,
    ) -> Result<Option<CanaryTelemetryWindow>, RolloutError>;
}

impl SloTelemetryProvider for Mutex<BTreeMap<String, CanaryTelemetryWindow>> {
    fn telemetry_window(
        &self,
        service: &str,
    ) -> Result<Option<CanaryTelemetryWindow>, RolloutError> {
        let guard = match self.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        Ok(guard.get(service).cloned())
    }
}

/// Callback-backed [`SloTelemetryProvider`] wrapping any thread-safe closure.
pub struct CallbackSloTelemetryProvider<F> {
    callback: F,
}

impl<F> CallbackSloTelemetryProvider<F>
where
    F: Fn(&str) -> Result<Option<CanaryTelemetryWindow>, RolloutError> + Send + Sync + 'static,
{
    pub fn new(callback: F) -> Self {
        Self { callback }
    }
}

impl<F> SloTelemetryProvider for CallbackSloTelemetryProvider<F>
where
    F: Fn(&str) -> Result<Option<CanaryTelemetryWindow>, RolloutError> + Send + Sync + 'static,
{
    fn telemetry_window(
        &self,
        service: &str,
    ) -> Result<Option<CanaryTelemetryWindow>, RolloutError> {
        (self.callback)(service)
    }
}

/// Composite [`SloTelemetryProvider`] that queries a live telemetry provider first and
/// falls back to a static snapshot map when the live provider has no window for a service.
pub struct LayeredSloTelemetryProvider {
    primary: Arc<dyn SloTelemetryProvider>,
    fallback: Arc<Mutex<BTreeMap<String, CanaryTelemetryWindow>>>,
}

impl LayeredSloTelemetryProvider {
    pub fn new(
        primary: Arc<dyn SloTelemetryProvider>,
        fallback: Arc<Mutex<BTreeMap<String, CanaryTelemetryWindow>>>,
    ) -> Self {
        Self { primary, fallback }
    }
}

impl SloTelemetryProvider for LayeredSloTelemetryProvider {
    fn telemetry_window(
        &self,
        service: &str,
    ) -> Result<Option<CanaryTelemetryWindow>, RolloutError> {
        if let Some(live_window) = self.primary.telemetry_window(service)? {
            return Ok(Some(live_window));
        }
        self.fallback.telemetry_window(service)
    }
}

/// Configurable SLO webhook HTTP server supporting live telemetry providers and/or static
/// window snapshots.
pub struct SloWebhookServer {
    provider: Arc<dyn SloTelemetryProvider>,
    max_concurrent_connections: usize,
    header_read_timeout: Duration,
}

impl SloWebhookServer {
    /// Creates an SLO webhook server backed by a static/mutable window map.
    pub fn from_static_store(store: Arc<Mutex<BTreeMap<String, CanaryTelemetryWindow>>>) -> Self {
        Self {
            provider: store,
            max_concurrent_connections: MAX_SLO_CONCURRENT_CONNS,
            header_read_timeout: SLO_HEADER_READ_TIMEOUT,
        }
    }

    /// Creates an SLO webhook server backed by any [`SloTelemetryProvider`].
    pub fn from_provider(provider: Arc<dyn SloTelemetryProvider>) -> Self {
        Self {
            provider,
            max_concurrent_connections: MAX_SLO_CONCURRENT_CONNS,
            header_read_timeout: SLO_HEADER_READ_TIMEOUT,
        }
    }

    /// Creates an SLO webhook server backed by a live telemetry callback closure.
    pub fn from_callback<F>(callback: F) -> Self
    where
        F: Fn(&str) -> Result<Option<CanaryTelemetryWindow>, RolloutError> + Send + Sync + 'static,
    {
        Self {
            provider: Arc::new(CallbackSloTelemetryProvider::new(callback)),
            max_concurrent_connections: MAX_SLO_CONCURRENT_CONNS,
            header_read_timeout: SLO_HEADER_READ_TIMEOUT,
        }
    }

    /// Attaches a static fallback map consulted whenever the primary provider returns `Ok(None)`.
    pub fn with_static_fallback(
        self,
        fallback: Arc<Mutex<BTreeMap<String, CanaryTelemetryWindow>>>,
    ) -> Self {
        Self {
            provider: Arc::new(LayeredSloTelemetryProvider::new(self.provider, fallback)),
            max_concurrent_connections: self.max_concurrent_connections,
            header_read_timeout: self.header_read_timeout,
        }
    }

    /// Overrides the maximum concurrent connection limit (default: 256).
    pub fn with_max_concurrent_connections(mut self, max_conns: usize) -> Self {
        self.max_concurrent_connections = max_conns;
        self
    }

    /// Overrides the HTTP/1 header read timeout (default: 15s).
    pub fn with_header_read_timeout(mut self, timeout: Duration) -> Self {
        self.header_read_timeout = timeout;
        self
    }

    /// Binds `bind_addr` and starts serving `GET /api/v1/slo-query?service=<svc>`.
    pub async fn start(self, bind_addr: SocketAddr) -> Result<SloServerHandle, RolloutError> {
        start_slo_webhook_server_inner(
            bind_addr,
            self.provider,
            self.max_concurrent_connections,
            self.header_read_timeout,
        )
        .await
    }
}

/// Binds `bind_addr` and serves `GET /api/v1/slo-query?service=<svc>` for `Argo Rollouts`
/// `AnalysisTemplate` `provider.web` (`jsonPath: "{$.ok}"`) and `KEDA` metrics without Prometheus.
pub async fn start_slo_webhook_server(
    bind_addr: SocketAddr,
    store: Arc<Mutex<BTreeMap<String, CanaryTelemetryWindow>>>,
) -> Result<SloServerHandle, RolloutError> {
    let provider: Arc<dyn SloTelemetryProvider> = store;
    start_slo_webhook_server_with_telemetry(bind_addr, provider).await
}

/// Binds `bind_addr` and serves `GET /api/v1/slo-query?service=<svc>` using a live
/// [`SloTelemetryProvider`] (e.g., querying `TelemetryStore` or a layered live+static provider).
pub async fn start_slo_webhook_server_with_telemetry(
    bind_addr: SocketAddr,
    provider: Arc<dyn SloTelemetryProvider>,
) -> Result<SloServerHandle, RolloutError> {
    start_slo_webhook_server_inner(
        bind_addr,
        provider,
        MAX_SLO_CONCURRENT_CONNS,
        SLO_HEADER_READ_TIMEOUT,
    )
    .await
}

async fn start_slo_webhook_server_inner(
    bind_addr: SocketAddr,
    provider: Arc<dyn SloTelemetryProvider>,
    max_concurrent_connections: usize,
    header_read_timeout: Duration,
) -> Result<SloServerHandle, RolloutError> {
    if max_concurrent_connections == 0 {
        return Err(RolloutError::InvalidInput(
            "SLO webhook max_concurrent_connections must be at least 1".to_string(),
        ));
    }

    let listener = TcpListener::bind(bind_addr).await?;
    let local_addr = listener.local_addr()?;
    let conn_semaphore = Arc::new(Semaphore::new(max_concurrent_connections));

    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    let (conn_shutdown_tx, conn_shutdown_rx) = watch::channel(false);

    let join_handle = tokio::spawn(async move {
        let mut conn_tasks = JoinSet::new();

        loop {
            // Reap completed connection tasks so `conn_tasks` never grows unboundedly.
            while conn_tasks.try_join_next().is_some() {}

            let permit = tokio::select! {
                _ = &mut shutdown_rx => {
                    let _ = conn_shutdown_tx.send(true);
                    break;
                }
                _ = conn_tasks.join_next(), if !conn_tasks.is_empty() => {
                    continue;
                }
                permit_res = Arc::clone(&conn_semaphore).acquire_owned() => {
                    match permit_res {
                        Ok(p) => p,
                        Err(_) => break,
                    }
                }
            };

            let accept_res = tokio::select! {
                _ = &mut shutdown_rx => {
                    drop(permit);
                    let _ = conn_shutdown_tx.send(true);
                    break;
                }
                _ = conn_tasks.join_next(), if !conn_tasks.is_empty() => {
                    drop(permit);
                    continue;
                }
                res = listener.accept() => res,
            };

            let Ok((stream, _peer)) = accept_res else {
                drop(permit);
                continue;
            };
            let _ = stream.set_nodelay(true);
            let io = TokioIo::new(stream);
            let provider_ref = Arc::clone(&provider);
            let mut watch_rx = conn_shutdown_rx.clone();

            conn_tasks.spawn(async move {
                let _conn_permit = permit;
                let svc = service_fn(move |req: Request<Incoming>| {
                    let provider_ref = Arc::clone(&provider_ref);
                    async move { Ok::<_, Infallible>(handle_slo_request(provider_ref, req)) }
                });

                let conn = http1::Builder::new()
                    .timer(TokioTimer::new())
                    .header_read_timeout(header_read_timeout)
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

        while conn_tasks.join_next().await.is_some() {}
    });

    Ok(SloServerHandle {
        local_addr,
        shutdown_tx: Some(shutdown_tx),
        join_handle: Some(join_handle),
    })
}

fn handle_slo_request(
    provider: Arc<dyn SloTelemetryProvider>,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    let path = req.uri().path();

    if path == "/healthz" {
        if req.method() != Method::GET {
            return json_response(
                StatusCode::METHOD_NOT_ALLOWED,
                &json!({ "error": "method not allowed" }),
            );
        }
        return json_response(StatusCode::OK, &json!({ "status": "ok" }));
    }

    if path != "/api/v1/slo-query" {
        return json_response(StatusCode::NOT_FOUND, &json!({ "error": "not found" }));
    }

    if req.method() != Method::GET {
        return json_response(
            StatusCode::METHOD_NOT_ALLOWED,
            &json!({ "error": "method not allowed" }),
        );
    }

    let service = req
        .uri()
        .query()
        .and_then(|q| parse_query_param(q, "service"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let Some(service_name) = service else {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "missing required query parameter 'service'" }),
        );
    };

    let window_opt = match provider.telemetry_window(&service_name) {
        Ok(win) => win,
        Err(err) => {
            return json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({ "error": format!("telemetry provider error: {err}") }),
            );
        }
    };

    let Some(window) = window_opt else {
        return json_response(
            StatusCode::NOT_FOUND,
            &json!({ "error": format!("unknown service: {service_name}") }),
        );
    };

    let evaluation = evaluate_canary_slo(&window);
    let promote = evaluation.decision == CanaryDecisionKind::Promote;
    let rollback = evaluation.decision == CanaryDecisionKind::Rollback;
    let payload = SloQueryResponse {
        ok: promote,
        promote,
        rollback,
        evaluation,
    };

    json_response(StatusCode::OK, &payload)
}

fn json_response<T: Serialize>(status: StatusCode, body: &T) -> Response<Full<Bytes>> {
    let bytes = serde_json::to_vec(body)
        .unwrap_or_else(|_| b"{\"error\":\"serialization failure\"}".to_vec());
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, bytes.len())
        .body(Full::new(Bytes::from(bytes)))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::from_static(b"{}"))))
}

fn parse_query_param(query: &str, target_key: &str) -> Option<String> {
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (raw_key, raw_val) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        if percent_decode(raw_key) == target_key {
            return Some(percent_decode(raw_val));
        }
    }
    None
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        match bytes[idx] {
            b'+' => {
                out.push(b' ');
                idx += 1;
            }
            b'%' if idx + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[idx + 1]), hex_val(bytes[idx + 2])) {
                    out.push((hi << 4) | lo);
                    idx += 3;
                } else {
                    out.push(bytes[idx]);
                    idx += 1;
                }
            }
            b => {
                out.push(b);
                idx += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
