//! Progressive canary rollout SLO analyzer and `Argo Rollouts` `provider.web` +
//! `KEDA` HTTP query endpoint (`/api/v1/slo-query`).

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_protocol::{CanaryDecisionKind, CanarySloEvaluation};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};

use crate::error::RolloutError;

const FLOAT_EPSILON: f64 = 1e-12;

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
/// Decision rules:
/// 1. If `sample_count < min_required_samples` -> [`CanaryDecisionKind::Hold`].
/// 2. If `canary_error_rate - baseline_error_rate > max_error_rate_delta` or
///    `(baseline_p99_ms > 0.0 && canary_p99_ms / baseline_p99_ms > max_p99_ratio)` ->
///    [`CanaryDecisionKind::Rollback`].
/// 3. Otherwise -> [`CanaryDecisionKind::Promote`].
pub fn evaluate_canary_slo(window: &CanaryTelemetryWindow) -> CanarySloEvaluation {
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
        || (error_delta - window.max_error_rate_delta) > FLOAT_EPSILON;

    let p99_ratio = if window.baseline_p99_ms > 0.0 {
        Some(window.canary_p99_ms / window.baseline_p99_ms)
    } else {
        None
    };
    let p99_breached = !window.canary_p99_ms.is_finite()
        || !window.baseline_p99_ms.is_finite()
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

/// Binds `bind_addr` and serves `GET /api/v1/slo-query?service=<svc>` for `Argo Rollouts`
/// `AnalysisTemplate` `provider.web` (`jsonPath: "{$.ok}"`) and `KEDA` metrics without Prometheus.
pub async fn start_slo_webhook_server(
    bind_addr: SocketAddr,
    store: Arc<Mutex<BTreeMap<String, CanaryTelemetryWindow>>>,
) -> Result<SloServerHandle, RolloutError> {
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
                    let store_ref = Arc::clone(&store);
                    let mut watch_rx = conn_shutdown_rx.clone();

                    conn_tasks.spawn(async move {
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let store_ref = Arc::clone(&store_ref);
                            async move {
                                Ok::<_, Infallible>(handle_slo_request(store_ref, req))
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

    Ok(SloServerHandle {
        local_addr,
        shutdown_tx: Some(shutdown_tx),
        join_handle: Some(join_handle),
    })
}

fn handle_slo_request(
    store: Arc<Mutex<BTreeMap<String, CanaryTelemetryWindow>>>,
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

    let window_opt = {
        let guard = match store.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.get(&service_name).cloned()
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
