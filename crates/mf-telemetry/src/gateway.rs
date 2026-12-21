//! Async Hyper HTTP/1.1 & HTTP/2 (h2c) OTLP Telemetry Gateway (`TelemetryGatewayServer`) ingesting
//! `/v1/traces`, `/v1/metrics`, `/v1/logs`, gRPC `/opentelemetry.proto.collector.*Service/Export`,
//! `/v1/prometheus/ingest`, and answering `/api/v1/query` for Perses dashboards, Argo Rollouts
//! web metrics, and KEDA scalers (`product-plan.md §3.8, §3.10, §8`).

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use chrono::{DateTime, SecondsFormat, Utc};
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto as hyper_auto;
use mf_protocol::now_utc_rfc3339;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch, Semaphore};
use tokio::task::{JoinHandle, JoinSet};

use crate::alarms::AlarmEngine;
use crate::clickhouse::ClickHouseClient;
use crate::otlp_proto::{
    decode_grpc_frames, decode_otlp_logs_proto, decode_otlp_metrics_proto,
    decode_otlp_traces_proto, decompress_otlp_body, encode_grpc_frame, encode_logs_export_response,
    encode_metrics_export_response, encode_trace_export_response, format_le_bound,
    GRPC_LOGS_EXPORT_PATH, GRPC_METRICS_EXPORT_PATH, GRPC_TRACE_EXPORT_PATH,
    MAX_OTLP_ATTRIBUTES_PER_REQUEST, MAX_OTLP_HISTOGRAM_BUCKETS, MAX_OTLP_RECORDS_PER_REQUEST,
};
use crate::prometheus::parse_prometheus_text;
use crate::promql::{
    evaluate_promql_instant, evaluate_promql_range, list_prometheus_label_values,
    list_prometheus_labels, parse_prom_step_ms, parse_prom_timestamp_ms,
};
use crate::store::{LogRecord, MetricPoint, ServiceSloSummary, SpanRecord, TelemetryStore};
use crate::TelemetryError;

/// Maximum permitted HTTP POST body size on [`TelemetryGatewayServer`] (16 MiB).
pub const MAX_GATEWAY_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Maximum concurrent active connections accepted by [`TelemetryGatewayServer`].
const MAX_CONCURRENT_GATEWAY_CONNS: usize = 256;

/// Maximum time allowed for a client to finish sending HTTP/1.1 request headers.
const GATEWAY_HEADER_READ_TIMEOUT: Duration = Duration::from_secs(15);

const DEFAULT_QUERY_WINDOW_LIMIT: usize = 1_000;
const MAX_QUERY_WINDOW_LIMIT: usize = 10_000;

/// JSON response payload returned by `GET /api/v1/query`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TelemetryQueryResponse {
    pub service: String,
    pub ok: bool,
    pub slo: ServiceSloSummary,
    #[serde(default)]
    pub metric: Option<String>,
    #[serde(default)]
    pub latest_metric_value: Option<f64>,
    #[serde(default)]
    pub metrics: Vec<MetricPoint>,
}

/// Async Hyper HTTP/1.1 OTLP (JSON, Protobuf, gRPC-framed), ClickHouse dual-pipeline,
/// and Prometheus/PromQL telemetry gateway server.
pub struct TelemetryGatewayServer {
    store: Arc<TelemetryStore>,
    alarm_engine: Option<Arc<AlarmEngine>>,
    clickhouse_client: Option<Arc<ClickHouseClient>>,
    skip_sqlite_when_clickhouse: bool,
}

impl std::fmt::Debug for TelemetryGatewayServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelemetryGatewayServer")
            .field("has_alarm_engine", &self.alarm_engine.is_some())
            .field("has_clickhouse_client", &self.clickhouse_client.is_some())
            .field(
                "skip_sqlite_when_clickhouse",
                &self.skip_sqlite_when_clickhouse,
            )
            .finish_non_exhaustive()
    }
}

impl TelemetryGatewayServer {
    /// Constructs a gateway server writing into `store`.
    pub fn new(store: Arc<TelemetryStore>) -> Self {
        Self {
            store,
            alarm_engine: None,
            clickhouse_client: None,
            skip_sqlite_when_clickhouse: false,
        }
    }

    /// Constructs a gateway server writing into `store` and automatically evaluating
    /// `alarm_engine` whenever trace batches arrive.
    pub fn with_alarm_engine(store: Arc<TelemetryStore>, alarm_engine: Arc<AlarmEngine>) -> Self {
        Self {
            store,
            alarm_engine: Some(alarm_engine),
            clickhouse_client: None,
            skip_sqlite_when_clickhouse: false,
        }
    }

    /// Attaches a live [`ClickHouseClient`] so every ingested OTLP JSON/Protobuf/gRPC and
    /// Prometheus batch is forwarded to ClickHouse (and, unless
    /// [`Self::with_skip_sqlite_when_clickhouse`] is enabled, also stored in local SQLite).
    pub fn with_clickhouse_client(mut self, client: Arc<ClickHouseClient>) -> Self {
        self.clickhouse_client = Some(client);
        self
    }

    /// When `skip` is `true` and a [`ClickHouseClient`] is attached, ingestion pipelines write
    /// directly to ClickHouse and skip dual-writing into the local SQLite WAL store.
    pub fn with_skip_sqlite_when_clickhouse(mut self, skip: bool) -> Self {
        self.skip_sqlite_when_clickhouse = skip;
        self
    }

    /// Returns whether SQLite dual-writes are skipped when ClickHouse is configured.
    pub fn skip_sqlite_when_clickhouse(&self) -> bool {
        self.skip_sqlite_when_clickhouse
    }

    /// Borrows the backing [`TelemetryStore`].
    pub fn store(&self) -> &Arc<TelemetryStore> {
        &self.store
    }

    /// Borrows the optional [`AlarmEngine`].
    pub fn alarm_engine(&self) -> Option<&Arc<AlarmEngine>> {
        self.alarm_engine.as_ref()
    }

    /// Borrows the optional [`ClickHouseClient`].
    pub fn clickhouse_client(&self) -> Option<&Arc<ClickHouseClient>> {
        self.clickhouse_client.as_ref()
    }

    /// Binds `bind_addr` and starts serving HTTP/1.1 & HTTP/2 (h2c) OTLP, gRPC, & query endpoints.
    pub async fn start_http_server(
        self: Arc<Self>,
        bind_addr: SocketAddr,
    ) -> Result<TelemetryGatewayHandle, TelemetryError> {
        let listener = TcpListener::bind(bind_addr).await?;
        let local_addr = listener.local_addr()?;

        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let (conn_shutdown_tx, conn_shutdown_rx) = watch::channel(false);
        let conn_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_GATEWAY_CONNS));

        let join_handle = tokio::spawn(async move {
            let mut conn_tasks = JoinSet::new();

            loop {
                while conn_tasks.try_join_next().is_some() {}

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
                        let Ok(permit) = Arc::clone(&conn_sem).try_acquire_owned() else {
                            drop(stream);
                            continue;
                        };
                        let _ = stream.set_nodelay(true);
                        let io = TokioIo::new(stream);
                        let server = Arc::clone(&self);
                        let mut watch_rx = conn_shutdown_rx.clone();

                        conn_tasks.spawn(async move {
                            let _permit = permit;
                            let svc = service_fn(move |req: Request<Incoming>| {
                                let server = Arc::clone(&server);
                                async move {
                                    Ok::<_, Infallible>(handle_gateway_request(server, req).await)
                                }
                            });

                            let mut builder = hyper_auto::Builder::new(TokioExecutor::new());
                            builder
                                .http1()
                                .timer(TokioTimer::new())
                                .header_read_timeout(GATEWAY_HEADER_READ_TIMEOUT);
                            let conn = builder.serve_connection(io, svc);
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

        Ok(TelemetryGatewayHandle {
            local_addr,
            shutdown_tx: Some(shutdown_tx),
            join_handle: Some(join_handle),
        })
    }
}

/// Handle to a running [`TelemetryGatewayServer`].
pub struct TelemetryGatewayHandle {
    pub local_addr: SocketAddr,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for TelemetryGatewayHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelemetryGatewayHandle")
            .field("local_addr", &self.local_addr)
            .finish_non_exhaustive()
    }
}

impl TelemetryGatewayHandle {
    /// Returns the bound local socket address.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Returns the base HTTP origin (`http://<addr>`).
    pub fn base_url(&self) -> String {
        format!("http://{}", self.local_addr)
    }

    /// Gracefully stops the listener and awaits active connections.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.await;
        }
    }
}

impl Drop for TelemetryGatewayHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            jh.abort();
        }
    }
}

async fn handle_gateway_request(
    server: Arc<TelemetryGatewayServer>,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = req.uri().query().map(str::to_string);
    let headers = req.headers().clone();

    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let content_encoding = headers
        .get(header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let grpc_encoding = headers
        .get("grpc-encoding")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    match (method.clone(), path.as_str()) {
        (Method::GET, "/healthz") => json_response(
            StatusCode::OK,
            &json!({
                "status": "ok",
                "service": "mf-telemetry",
            }),
        ),

        (Method::POST, "/v1/traces") => {
            let raw_body = match read_limited_body(req.into_body()).await {
                Ok(b) => b,
                Err(resp) => return *resp,
            };
            let is_proto = is_protobuf_content_type(content_type.as_deref());
            let decoded = tokio::task::spawn_blocking(move || {
                let body = decompress_otlp_body(&raw_body, content_encoding.as_deref())?;
                if is_proto {
                    decode_otlp_traces_proto(&body)
                } else {
                    parse_otlp_traces_json(&body)
                }
            })
            .await;

            let spans = match decoded {
                Ok(Ok(s)) => s,
                Ok(Err(TelemetryError::PayloadTooLarge(msg))) => {
                    return error_response(StatusCode::PAYLOAD_TOO_LARGE, msg)
                }
                Ok(Err(err)) => return error_response(StatusCode::BAD_REQUEST, err.to_string()),
                Err(join_err) => {
                    return error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("decode task join error: {join_err}"),
                    )
                }
            };

            match ingest_spans_pipeline(&server, spans).await {
                Ok((ingested, active_alarms)) => {
                    if is_proto {
                        protobuf_response(StatusCode::OK, encode_trace_export_response())
                    } else {
                        json_response(
                            StatusCode::OK,
                            &json!({
                                "ingested_spans": ingested,
                                "active_alarms": active_alarms,
                            }),
                        )
                    }
                }
                Err(resp) => *resp,
            }
        }

        (Method::POST, "/v1/metrics") => {
            let raw_body = match read_limited_body(req.into_body()).await {
                Ok(b) => b,
                Err(resp) => return *resp,
            };
            let is_proto = is_protobuf_content_type(content_type.as_deref());
            let decoded = tokio::task::spawn_blocking(move || {
                let body = decompress_otlp_body(&raw_body, content_encoding.as_deref())?;
                if is_proto {
                    decode_otlp_metrics_proto(&body)
                } else {
                    parse_otlp_metrics_json(&body)
                }
            })
            .await;

            let metrics = match decoded {
                Ok(Ok(m)) => m,
                Ok(Err(TelemetryError::PayloadTooLarge(msg))) => {
                    return error_response(StatusCode::PAYLOAD_TOO_LARGE, msg)
                }
                Ok(Err(err)) => return error_response(StatusCode::BAD_REQUEST, err.to_string()),
                Err(join_err) => {
                    return error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("decode task join error: {join_err}"),
                    )
                }
            };

            match ingest_metrics_pipeline(&server, metrics).await {
                Ok(ingested) => {
                    if is_proto {
                        protobuf_response(StatusCode::OK, encode_metrics_export_response())
                    } else {
                        json_response(
                            StatusCode::OK,
                            &json!({
                                "ingested_metrics": ingested,
                            }),
                        )
                    }
                }
                Err(resp) => *resp,
            }
        }

        (Method::POST, "/v1/logs") => {
            let raw_body = match read_limited_body(req.into_body()).await {
                Ok(b) => b,
                Err(resp) => return *resp,
            };
            let is_proto = is_protobuf_content_type(content_type.as_deref());
            let decoded = tokio::task::spawn_blocking(move || {
                let body = decompress_otlp_body(&raw_body, content_encoding.as_deref())?;
                if is_proto {
                    decode_otlp_logs_proto(&body)
                } else {
                    parse_otlp_logs_json(&body)
                }
            })
            .await;

            let logs = match decoded {
                Ok(Ok(l)) => l,
                Ok(Err(TelemetryError::PayloadTooLarge(msg))) => {
                    return error_response(StatusCode::PAYLOAD_TOO_LARGE, msg)
                }
                Ok(Err(err)) => return error_response(StatusCode::BAD_REQUEST, err.to_string()),
                Err(join_err) => {
                    return error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("decode task join error: {join_err}"),
                    )
                }
            };

            match ingest_logs_pipeline(&server, logs).await {
                Ok(ingested) => {
                    if is_proto {
                        protobuf_response(StatusCode::OK, encode_logs_export_response())
                    } else {
                        json_response(
                            StatusCode::OK,
                            &json!({
                                "ingested_logs": ingested,
                            }),
                        )
                    }
                }
                Err(resp) => *resp,
            }
        }

        // gRPC-framed OTLP collector service endpoints
        (Method::POST, GRPC_TRACE_EXPORT_PATH) => {
            let raw_body = match read_limited_body(req.into_body()).await {
                Ok(b) => b,
                Err(resp) => return *resp,
            };
            let decoded = tokio::task::spawn_blocking(move || -> Result<Vec<SpanRecord>, TelemetryError> {
                let outer = decompress_otlp_body(&raw_body, content_encoding.as_deref())?;
                let frames = decode_grpc_frames(&outer, grpc_encoding.as_deref())?;
                let mut all_spans = Vec::new();
                let mut total_attrs = 0usize;
                for frame in &frames {
                    let batch = decode_otlp_traces_proto(frame)?;
                    if all_spans.len().saturating_add(batch.len()) > MAX_OTLP_RECORDS_PER_REQUEST {
                        return Err(TelemetryError::PayloadTooLarge(format!(
                            "OTLP gRPC trace request exceeds maximum of {MAX_OTLP_RECORDS_PER_REQUEST} spans"
                        )));
                    }
                    for s in &batch {
                        total_attrs = total_attrs.saturating_add(s.attributes.len());
                    }
                    if total_attrs > MAX_OTLP_ATTRIBUTES_PER_REQUEST {
                        return Err(TelemetryError::PayloadTooLarge(format!(
                            "OTLP gRPC trace request exceeds maximum of {MAX_OTLP_ATTRIBUTES_PER_REQUEST} total attributes"
                        )));
                    }
                    all_spans.extend(batch);
                }
                Ok(all_spans)
            })
            .await;

            let all_spans = match decoded {
                Ok(Ok(s)) => s,
                Ok(Err(TelemetryError::PayloadTooLarge(msg))) => {
                    return grpc_error_response(StatusCode::PAYLOAD_TOO_LARGE, 8, msg)
                }
                Ok(Err(err)) => {
                    return grpc_error_response(StatusCode::BAD_REQUEST, 3, err.to_string())
                }
                Err(join_err) => {
                    return grpc_error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        13,
                        format!("decode task join error: {join_err}"),
                    )
                }
            };
            match ingest_spans_pipeline(&server, all_spans).await {
                Ok(_) => grpc_ok_response(&encode_trace_export_response()),
                Err(resp) => *resp,
            }
        }

        (Method::POST, GRPC_METRICS_EXPORT_PATH) => {
            let raw_body = match read_limited_body(req.into_body()).await {
                Ok(b) => b,
                Err(resp) => return *resp,
            };
            let decoded = tokio::task::spawn_blocking(move || -> Result<Vec<MetricPoint>, TelemetryError> {
                let outer = decompress_otlp_body(&raw_body, content_encoding.as_deref())?;
                let frames = decode_grpc_frames(&outer, grpc_encoding.as_deref())?;
                let mut all_metrics = Vec::new();
                let mut total_attrs = 0usize;
                for frame in &frames {
                    let batch = decode_otlp_metrics_proto(frame)?;
                    if all_metrics.len().saturating_add(batch.len()) > MAX_OTLP_RECORDS_PER_REQUEST {
                        return Err(TelemetryError::PayloadTooLarge(format!(
                            "OTLP gRPC metrics request exceeds maximum of {MAX_OTLP_RECORDS_PER_REQUEST} metric samples"
                        )));
                    }
                    for m in &batch {
                        total_attrs = total_attrs.saturating_add(m.labels.len());
                    }
                    if total_attrs > MAX_OTLP_ATTRIBUTES_PER_REQUEST {
                        return Err(TelemetryError::PayloadTooLarge(format!(
                            "OTLP gRPC metrics request exceeds maximum of {MAX_OTLP_ATTRIBUTES_PER_REQUEST} total attributes"
                        )));
                    }
                    all_metrics.extend(batch);
                }
                Ok(all_metrics)
            })
            .await;

            let all_metrics = match decoded {
                Ok(Ok(m)) => m,
                Ok(Err(TelemetryError::PayloadTooLarge(msg))) => {
                    return grpc_error_response(StatusCode::PAYLOAD_TOO_LARGE, 8, msg)
                }
                Ok(Err(err)) => {
                    return grpc_error_response(StatusCode::BAD_REQUEST, 3, err.to_string())
                }
                Err(join_err) => {
                    return grpc_error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        13,
                        format!("decode task join error: {join_err}"),
                    )
                }
            };
            match ingest_metrics_pipeline(&server, all_metrics).await {
                Ok(_) => grpc_ok_response(&encode_metrics_export_response()),
                Err(resp) => *resp,
            }
        }

        (Method::POST, GRPC_LOGS_EXPORT_PATH) => {
            let raw_body = match read_limited_body(req.into_body()).await {
                Ok(b) => b,
                Err(resp) => return *resp,
            };
            let decoded = tokio::task::spawn_blocking(move || -> Result<Vec<LogRecord>, TelemetryError> {
                let outer = decompress_otlp_body(&raw_body, content_encoding.as_deref())?;
                let frames = decode_grpc_frames(&outer, grpc_encoding.as_deref())?;
                let mut all_logs = Vec::new();
                let mut total_attrs = 0usize;
                for frame in &frames {
                    let batch = decode_otlp_logs_proto(frame)?;
                    if all_logs.len().saturating_add(batch.len()) > MAX_OTLP_RECORDS_PER_REQUEST {
                        return Err(TelemetryError::PayloadTooLarge(format!(
                            "OTLP gRPC logs request exceeds maximum of {MAX_OTLP_RECORDS_PER_REQUEST} log records"
                        )));
                    }
                    for l in &batch {
                        total_attrs = total_attrs.saturating_add(l.attributes.len());
                    }
                    if total_attrs > MAX_OTLP_ATTRIBUTES_PER_REQUEST {
                        return Err(TelemetryError::PayloadTooLarge(format!(
                            "OTLP gRPC logs request exceeds maximum of {MAX_OTLP_ATTRIBUTES_PER_REQUEST} total attributes"
                        )));
                    }
                    all_logs.extend(batch);
                }
                Ok(all_logs)
            })
            .await;

            let all_logs = match decoded {
                Ok(Ok(l)) => l,
                Ok(Err(TelemetryError::PayloadTooLarge(msg))) => {
                    return grpc_error_response(StatusCode::PAYLOAD_TOO_LARGE, 8, msg)
                }
                Ok(Err(err)) => {
                    return grpc_error_response(StatusCode::BAD_REQUEST, 3, err.to_string())
                }
                Err(join_err) => {
                    return grpc_error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        13,
                        format!("decode task join error: {join_err}"),
                    )
                }
            };
            match ingest_logs_pipeline(&server, all_logs).await {
                Ok(_) => grpc_ok_response(&encode_logs_export_response()),
                Err(resp) => *resp,
            }
        }

        (Method::POST, "/v1/prometheus/ingest") => {
            let raw_body = match read_limited_body(req.into_body()).await {
                Ok(b) => b,
                Err(resp) => return *resp,
            };
            let service = parse_query_param(query.as_deref(), "service")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "default".to_string());
            let svc_clone = service.clone();
            let decoded =
                tokio::task::spawn_blocking(move || -> Result<Vec<MetricPoint>, TelemetryError> {
                    let body = decompress_otlp_body(&raw_body, content_encoding.as_deref())?;
                    let raw_text = std::str::from_utf8(&body).map_err(|err| {
                        TelemetryError::InvalidPayload(format!(
                            "Prometheus exposition must be UTF-8: {err}"
                        ))
                    })?;
                    parse_prometheus_text(raw_text, &svc_clone)
                })
                .await;

            let points = match decoded {
                Ok(Ok(p)) => p,
                Ok(Err(TelemetryError::PayloadTooLarge(msg))) => {
                    return error_response(StatusCode::PAYLOAD_TOO_LARGE, msg)
                }
                Ok(Err(err)) => return error_response(StatusCode::BAD_REQUEST, err.to_string()),
                Err(join_err) => {
                    return error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("decode task join error: {join_err}"),
                    )
                }
            };
            match ingest_metrics_pipeline(&server, points).await {
                Ok(ingested) => json_response(
                    StatusCode::OK,
                    &json!({
                        "service": service,
                        "ingested_metrics": ingested,
                    }),
                ),
                Err(resp) => *resp,
            }
        }

        (Method::GET | Method::POST, "/api/v1/query") => {
            let params = match collect_prom_api_params(&method, query.as_deref(), req).await {
                Ok(p) => p,
                Err(resp) => return *resp,
            };

            if let Some(promql_query) = params.get("query").cloned() {
                let eval_time_ms = match params
                    .get("time")
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                {
                    Some(raw_ts) => match parse_prom_timestamp_ms(raw_ts) {
                        Ok(ms) => Some(ms),
                        Err(err) => {
                            return prom_error_response(StatusCode::BAD_REQUEST, err.to_string())
                        }
                    },
                    None => None,
                };

                let store = Arc::clone(&server.store);
                let outcome = tokio::task::spawn_blocking(move || {
                    evaluate_promql_instant(&store, &promql_query, eval_time_ms)
                })
                .await;

                return match outcome {
                    Ok(Ok(res)) => json_response(StatusCode::OK, &res.to_prometheus_api_json()),
                    Ok(Err(TelemetryError::InvalidInput(msg))) => {
                        prom_error_response(StatusCode::BAD_REQUEST, msg)
                    }
                    Ok(Err(err)) => {
                        prom_error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
                    }
                    Err(join_err) => prom_error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("task join error: {join_err}"),
                    ),
                };
            }

            if method != Method::GET {
                return prom_error_response(
                    StatusCode::BAD_REQUEST,
                    "missing required parameter `query`",
                );
            }

            let Some(service) = params
                .get("service")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            else {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "missing required query parameter `service`",
                );
            };
            let metric_opt = params
                .get("metric")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let limit = params
                .get("limit")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(DEFAULT_QUERY_WINDOW_LIMIT)
                .clamp(1, MAX_QUERY_WINDOW_LIMIT);

            let store = Arc::clone(&server.store);
            let svc_clone = service.clone();
            let metric_clone = metric_opt.clone();

            let outcome = tokio::task::spawn_blocking(
                move || -> Result<TelemetryQueryResponse, TelemetryError> {
                    let slo = store.service_slo_summary(&svc_clone, limit)?;
                    let metrics = if let Some(ref metric_name) = metric_clone {
                        store.metric_series(&svc_clone, metric_name, limit)?
                    } else {
                        Vec::new()
                    };
                    let latest_metric_value = metrics.last().map(|m| m.value);
                    let ok = slo.error_rate < 0.05;
                    Ok(TelemetryQueryResponse {
                        service: svc_clone,
                        ok,
                        slo,
                        metric: metric_clone,
                        latest_metric_value,
                        metrics,
                    })
                },
            )
            .await;

            match outcome {
                Ok(Ok(payload)) => json_response(StatusCode::OK, &payload),
                Ok(Err(err)) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
                Err(join_err) => error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("task join error: {join_err}"),
                ),
            }
        }

        (Method::GET | Method::POST, "/api/v1/query_range") => {
            let params = match collect_prom_api_params(&method, query.as_deref(), req).await {
                Ok(p) => p,
                Err(resp) => return *resp,
            };
            let Some(promql_query) = params.get("query").cloned() else {
                return prom_error_response(
                    StatusCode::BAD_REQUEST,
                    "missing required parameter `query`",
                );
            };
            let Some(raw_start) = params.get("start") else {
                return prom_error_response(
                    StatusCode::BAD_REQUEST,
                    "missing required parameter `start`",
                );
            };
            let Some(raw_end) = params.get("end") else {
                return prom_error_response(
                    StatusCode::BAD_REQUEST,
                    "missing required parameter `end`",
                );
            };
            let Some(raw_step) = params.get("step") else {
                return prom_error_response(
                    StatusCode::BAD_REQUEST,
                    "missing required parameter `step`",
                );
            };

            let start_ms = match parse_prom_timestamp_ms(raw_start) {
                Ok(v) => v,
                Err(err) => return prom_error_response(StatusCode::BAD_REQUEST, err.to_string()),
            };
            let end_ms = match parse_prom_timestamp_ms(raw_end) {
                Ok(v) => v,
                Err(err) => return prom_error_response(StatusCode::BAD_REQUEST, err.to_string()),
            };
            let step_ms = match parse_prom_step_ms(raw_step) {
                Ok(v) => v,
                Err(err) => return prom_error_response(StatusCode::BAD_REQUEST, err.to_string()),
            };

            let store = Arc::clone(&server.store);
            let outcome = tokio::task::spawn_blocking(move || {
                evaluate_promql_range(&store, &promql_query, start_ms, end_ms, step_ms)
            })
            .await;

            match outcome {
                Ok(Ok(res)) => json_response(StatusCode::OK, &res.to_prometheus_api_json()),
                Ok(Err(TelemetryError::InvalidInput(msg))) => {
                    prom_error_response(StatusCode::BAD_REQUEST, msg)
                }
                Ok(Err(err)) => {
                    prom_error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
                }
                Err(join_err) => prom_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("task join error: {join_err}"),
                ),
            }
        }

        (Method::GET | Method::POST, "/api/v1/labels") => {
            let store = Arc::clone(&server.store);
            let outcome = tokio::task::spawn_blocking(move || list_prometheus_labels(&store)).await;
            match outcome {
                Ok(Ok(labels)) => json_response(
                    StatusCode::OK,
                    &json!({
                        "status": "success",
                        "data": labels,
                    }),
                ),
                Ok(Err(err)) => {
                    prom_error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
                }
                Err(join_err) => prom_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("task join error: {join_err}"),
                ),
            }
        }

        (Method::GET, p) if p.starts_with("/api/v1/label/") && p.ends_with("/values") => {
            let inner = &p["/api/v1/label/".len()..p.len() - "/values".len()];
            if inner.is_empty() || inner.contains('/') {
                return error_response(StatusCode::NOT_FOUND, "not found");
            }
            let label_name = percent_decode(inner);
            let store = Arc::clone(&server.store);
            let outcome = tokio::task::spawn_blocking(move || {
                list_prometheus_label_values(&store, &label_name)
            })
            .await;
            match outcome {
                Ok(Ok(vals)) => json_response(
                    StatusCode::OK,
                    &json!({
                        "status": "success",
                        "data": vals,
                    }),
                ),
                Ok(Err(err)) => {
                    prom_error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
                }
                Err(join_err) => prom_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("task join error: {join_err}"),
                ),
            }
        }

        _ => error_response(StatusCode::NOT_FOUND, "not found"),
    }
}

async fn ingest_spans_pipeline(
    server: &TelemetryGatewayServer,
    spans: Vec<SpanRecord>,
) -> Result<(usize, usize), Box<Response<Full<Bytes>>>> {
    let ch_opt = server.clickhouse_client.clone();
    if server.skip_sqlite_when_clickhouse {
        if let Some(ch) = ch_opt {
            let count = spans.len();
            if let Err(err) = ch.insert_spans(&spans).await {
                return match err {
                    TelemetryError::InvalidInput(msg) => {
                        Err(Box::new(error_response(StatusCode::BAD_REQUEST, msg)))
                    }
                    other => Err(Box::new(error_response(
                        StatusCode::BAD_GATEWAY,
                        other.to_string(),
                    ))),
                };
            }
            return Ok((count, 0));
        }
    }

    let spans_for_ch = if ch_opt.is_some() {
        Some(spans.clone())
    } else {
        None
    };

    let store = Arc::clone(&server.store);
    let alarm_engine = server.alarm_engine.clone();
    let outcome = tokio::task::spawn_blocking(move || -> Result<(usize, usize), TelemetryError> {
        let count = store.insert_spans(&spans)?;
        let active_alarms = if let Some(engine) = alarm_engine {
            engine.evaluate_registered_rules(&store)?.len()
        } else {
            0
        };
        Ok((count, active_alarms))
    })
    .await;

    let (ingested, active_alarms) = match outcome {
        Ok(Ok(pair)) => pair,
        Ok(Err(TelemetryError::InvalidInput(msg))) => {
            return Err(Box::new(error_response(StatusCode::BAD_REQUEST, msg)))
        }
        Ok(Err(err)) => {
            return Err(Box::new(error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                err.to_string(),
            )))
        }
        Err(join_err) => {
            return Err(Box::new(error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("task join error: {join_err}"),
            )))
        }
    };

    if let (Some(ch), Some(ch_spans)) = (ch_opt, spans_for_ch) {
        if let Err(err) = ch.insert_spans(&ch_spans).await {
            return Err(Box::new(error_response(
                StatusCode::BAD_GATEWAY,
                err.to_string(),
            )));
        }
    }

    Ok((ingested, active_alarms))
}

async fn ingest_metrics_pipeline(
    server: &TelemetryGatewayServer,
    metrics: Vec<MetricPoint>,
) -> Result<usize, Box<Response<Full<Bytes>>>> {
    let ch_opt = server.clickhouse_client.clone();
    if server.skip_sqlite_when_clickhouse {
        if let Some(ch) = ch_opt {
            let finite_count = metrics.iter().filter(|m| m.value.is_finite()).count();
            if let Err(err) = ch.insert_metrics(&metrics).await {
                return match err {
                    TelemetryError::InvalidInput(msg) => {
                        Err(Box::new(error_response(StatusCode::BAD_REQUEST, msg)))
                    }
                    other => Err(Box::new(error_response(
                        StatusCode::BAD_GATEWAY,
                        other.to_string(),
                    ))),
                };
            }
            return Ok(finite_count);
        }
    }

    let metrics_for_ch = if ch_opt.is_some() {
        Some(metrics.clone())
    } else {
        None
    };

    let store = Arc::clone(&server.store);
    let outcome = tokio::task::spawn_blocking(move || store.insert_metrics(&metrics)).await;
    let ingested = match outcome {
        Ok(Ok(count)) => count,
        Ok(Err(TelemetryError::InvalidInput(msg))) => {
            return Err(Box::new(error_response(StatusCode::BAD_REQUEST, msg)))
        }
        Ok(Err(err)) => {
            return Err(Box::new(error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                err.to_string(),
            )))
        }
        Err(join_err) => {
            return Err(Box::new(error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("task join error: {join_err}"),
            )))
        }
    };

    if let (Some(ch), Some(ch_metrics)) = (ch_opt, metrics_for_ch) {
        if let Err(err) = ch.insert_metrics(&ch_metrics).await {
            return Err(Box::new(error_response(
                StatusCode::BAD_GATEWAY,
                err.to_string(),
            )));
        }
    }

    Ok(ingested)
}

async fn ingest_logs_pipeline(
    server: &TelemetryGatewayServer,
    logs: Vec<LogRecord>,
) -> Result<usize, Box<Response<Full<Bytes>>>> {
    let ch_opt = server.clickhouse_client.clone();
    if server.skip_sqlite_when_clickhouse {
        if let Some(ch) = ch_opt {
            let count = logs.len();
            if let Err(err) = ch.insert_logs(&logs).await {
                return match err {
                    TelemetryError::InvalidInput(msg) => {
                        Err(Box::new(error_response(StatusCode::BAD_REQUEST, msg)))
                    }
                    other => Err(Box::new(error_response(
                        StatusCode::BAD_GATEWAY,
                        other.to_string(),
                    ))),
                };
            }
            return Ok(count);
        }
    }

    let logs_for_ch = if ch_opt.is_some() {
        Some(logs.clone())
    } else {
        None
    };

    let store = Arc::clone(&server.store);
    let outcome = tokio::task::spawn_blocking(move || store.insert_logs(&logs)).await;
    let ingested = match outcome {
        Ok(Ok(count)) => count,
        Ok(Err(TelemetryError::InvalidInput(msg))) => {
            return Err(Box::new(error_response(StatusCode::BAD_REQUEST, msg)))
        }
        Ok(Err(err)) => {
            return Err(Box::new(error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                err.to_string(),
            )))
        }
        Err(join_err) => {
            return Err(Box::new(error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("task join error: {join_err}"),
            )))
        }
    };

    if let (Some(ch), Some(ch_logs)) = (ch_opt, logs_for_ch) {
        if let Err(err) = ch.insert_logs(&ch_logs).await {
            return Err(Box::new(error_response(
                StatusCode::BAD_GATEWAY,
                err.to_string(),
            )));
        }
    }

    Ok(ingested)
}

async fn collect_prom_api_params(
    method: &Method,
    query: Option<&str>,
    req: Request<Incoming>,
) -> Result<BTreeMap<String, String>, Box<Response<Full<Bytes>>>> {
    let mut params = BTreeMap::new();
    if let Some(q) = query {
        parse_urlencoded_pairs(q, &mut params);
    }
    if *method == Method::POST {
        let is_form = req
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|ct| {
                ct.to_ascii_lowercase()
                    .starts_with("application/x-www-form-urlencoded")
            })
            .unwrap_or(true);
        let body = read_limited_body(req.into_body()).await?;
        if is_form && !body.is_empty() {
            if let Ok(form_str) = std::str::from_utf8(&body) {
                parse_urlencoded_pairs(form_str, &mut params);
            }
        }
    }
    Ok(params)
}

fn parse_urlencoded_pairs(raw: &str, out: &mut BTreeMap<String, String>) {
    for pair in raw.split('&') {
        let trimmed = pair.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (k, v) = trimmed.split_once('=').unwrap_or((trimmed, ""));
        out.insert(percent_decode(k), percent_decode(v));
    }
}

fn is_protobuf_content_type(content_type: Option<&str>) -> bool {
    let Some(ct) = content_type else {
        return false;
    };
    let media = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    media == "application/x-protobuf" || media == "application/protobuf"
}

fn protobuf_response(status: StatusCode, proto_bytes: Vec<u8>) -> Response<Full<Bytes>> {
    let len = proto_bytes.len();
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/x-protobuf")
        .header(header::CONTENT_LENGTH, len)
        .body(Full::new(Bytes::from(proto_bytes)))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
}

fn grpc_ok_response(proto_bytes: &[u8]) -> Response<Full<Bytes>> {
    let framed = encode_grpc_frame(proto_bytes).unwrap_or_else(|_| vec![0, 0, 0, 0, 0]);
    let len = framed.len();
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/grpc+proto")
        .header("grpc-status", "0")
        .header(header::CONTENT_LENGTH, len)
        .body(Full::new(Bytes::from(framed)))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
}

fn grpc_error_response(
    http_status: StatusCode,
    grpc_code: u8,
    message: impl Into<String>,
) -> Response<Full<Bytes>> {
    let msg = message.into();
    let sanitized_msg: String = msg.chars().filter(|c| *c != '\r' && *c != '\n').collect();
    let payload = serde_json::to_vec(&json!({ "error": msg })).unwrap_or_default();
    Response::builder()
        .status(http_status)
        .header(header::CONTENT_TYPE, "application/grpc+proto")
        .header("grpc-status", grpc_code.to_string())
        .header("grpc-message", sanitized_msg)
        .header(header::CONTENT_LENGTH, payload.len())
        .body(Full::new(Bytes::from(payload)))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
}

fn prom_error_response(status: StatusCode, message: impl Into<String>) -> Response<Full<Bytes>> {
    json_response(
        status,
        &json!({
            "status": "error",
            "errorType": "bad_data",
            "error": message.into(),
        }),
    )
}

fn validate_spans_batch_bounds(spans: &[SpanRecord]) -> Result<(), TelemetryError> {
    if spans.len() > MAX_OTLP_RECORDS_PER_REQUEST {
        return Err(TelemetryError::PayloadTooLarge(format!(
            "OTLP trace request exceeds maximum of {MAX_OTLP_RECORDS_PER_REQUEST} spans"
        )));
    }
    let mut total_attrs = 0usize;
    for s in spans {
        total_attrs = total_attrs.saturating_add(s.attributes.len());
        if total_attrs > MAX_OTLP_ATTRIBUTES_PER_REQUEST {
            return Err(TelemetryError::PayloadTooLarge(format!(
                "OTLP trace request exceeds maximum of {MAX_OTLP_ATTRIBUTES_PER_REQUEST} total attributes"
            )));
        }
    }
    Ok(())
}

fn validate_metrics_batch_bounds(metrics: &[MetricPoint]) -> Result<(), TelemetryError> {
    if metrics.len() > MAX_OTLP_RECORDS_PER_REQUEST {
        return Err(TelemetryError::PayloadTooLarge(format!(
            "OTLP metrics request exceeds maximum of {MAX_OTLP_RECORDS_PER_REQUEST} metric samples"
        )));
    }
    let mut total_attrs = 0usize;
    for m in metrics {
        total_attrs = total_attrs.saturating_add(m.labels.len());
        if total_attrs > MAX_OTLP_ATTRIBUTES_PER_REQUEST {
            return Err(TelemetryError::PayloadTooLarge(format!(
                "OTLP metrics request exceeds maximum of {MAX_OTLP_ATTRIBUTES_PER_REQUEST} total attributes"
            )));
        }
    }
    Ok(())
}

fn validate_logs_batch_bounds(logs: &[LogRecord]) -> Result<(), TelemetryError> {
    if logs.len() > MAX_OTLP_RECORDS_PER_REQUEST {
        return Err(TelemetryError::PayloadTooLarge(format!(
            "OTLP logs request exceeds maximum of {MAX_OTLP_RECORDS_PER_REQUEST} log records"
        )));
    }
    let mut total_attrs = 0usize;
    for l in logs {
        total_attrs = total_attrs.saturating_add(l.attributes.len());
        if total_attrs > MAX_OTLP_ATTRIBUTES_PER_REQUEST {
            return Err(TelemetryError::PayloadTooLarge(format!(
                "OTLP logs request exceeds maximum of {MAX_OTLP_ATTRIBUTES_PER_REQUEST} total attributes"
            )));
        }
    }
    Ok(())
}

fn push_json_metric_point(
    out: &mut Vec<MetricPoint>,
    total_attrs: &mut usize,
    point: MetricPoint,
) -> Result<(), TelemetryError> {
    if out.len() >= MAX_OTLP_RECORDS_PER_REQUEST {
        return Err(TelemetryError::PayloadTooLarge(format!(
            "OTLP metrics request exceeds maximum of {MAX_OTLP_RECORDS_PER_REQUEST} metric samples"
        )));
    }
    *total_attrs = total_attrs.saturating_add(point.labels.len());
    if *total_attrs > MAX_OTLP_ATTRIBUTES_PER_REQUEST {
        return Err(TelemetryError::PayloadTooLarge(format!(
            "OTLP metrics request exceeds maximum of {MAX_OTLP_ATTRIBUTES_PER_REQUEST} total attributes"
        )));
    }
    out.push(point);
    Ok(())
}

/// Parses an OTLP/JSON `ExportTraceServiceRequest` (`resourceSpans -> scopeSpans -> spans`)
/// or simplified `Vec<SpanRecord>` / `{"spans": [...]}` payload.
pub fn parse_otlp_traces_json(raw: &[u8]) -> Result<Vec<SpanRecord>, TelemetryError> {
    let root: Value = serde_json::from_slice(raw)
        .map_err(|e| TelemetryError::InvalidPayload(format!("invalid traces JSON: {e}")))?;

    if root.is_array() {
        let spans = serde_json::from_value::<Vec<SpanRecord>>(root).map_err(|e| {
            TelemetryError::InvalidPayload(format!("invalid SpanRecord array: {e}"))
        })?;
        validate_spans_batch_bounds(&spans)?;
        return Ok(spans);
    }

    let Some(obj) = root.as_object() else {
        return Err(TelemetryError::InvalidPayload(
            "traces payload must be a JSON object or array".to_string(),
        ));
    };

    if let Some(spans_val) = obj.get("spans") {
        let spans = serde_json::from_value::<Vec<SpanRecord>>(spans_val.clone())
            .map_err(|e| TelemetryError::InvalidPayload(format!("invalid `spans` array: {e}")))?;
        validate_spans_batch_bounds(&spans)?;
        return Ok(spans);
    }

    let Some(resource_spans) = obj
        .get("resourceSpans")
        .or_else(|| obj.get("resource_spans"))
        .and_then(Value::as_array)
    else {
        return Err(TelemetryError::InvalidPayload(
            "missing `resourceSpans` or `spans` in traces payload".to_string(),
        ));
    };

    let now_default = now_utc_rfc3339();
    let mut out = Vec::new();
    let mut total_attrs = 0usize;

    for rs in resource_spans {
        let Some(rs_obj) = rs.as_object() else {
            continue;
        };
        let resource_attrs = extract_resource_attributes(rs_obj.get("resource"));
        let service_name = resource_attrs
            .get("service.name")
            .or_else(|| resource_attrs.get("service_name"))
            .cloned()
            .unwrap_or_else(|| "unknown-service".to_string());

        let scope_spans = rs_obj
            .get("scopeSpans")
            .or_else(|| rs_obj.get("scope_spans"))
            .or_else(|| rs_obj.get("instrumentationLibrarySpans"))
            .and_then(Value::as_array);
        let Some(scopes) = scope_spans else {
            continue;
        };

        for scope in scopes {
            let scope_attrs = scope
                .as_object()
                .and_then(|s| s.get("scope"))
                .and_then(Value::as_object)
                .map(|sc| parse_otel_attributes(sc.get("attributes")))
                .unwrap_or_default();
            let Some(spans) = scope
                .as_object()
                .and_then(|s| s.get("spans"))
                .and_then(Value::as_array)
            else {
                continue;
            };

            for span_val in spans {
                let Some(span_obj) = span_val.as_object() else {
                    continue;
                };
                if out.len() >= MAX_OTLP_RECORDS_PER_REQUEST {
                    return Err(TelemetryError::PayloadTooLarge(format!(
                        "OTLP trace request exceeds maximum of {MAX_OTLP_RECORDS_PER_REQUEST} spans"
                    )));
                }
                let trace_id = extract_str(span_obj, &["traceId", "trace_id"]).unwrap_or_default();
                let span_id = extract_str(span_obj, &["spanId", "span_id"]).unwrap_or_default();
                if trace_id.is_empty() || span_id.is_empty() {
                    return Err(TelemetryError::InvalidPayload(
                        "OTLP span missing `traceId` or `spanId`".to_string(),
                    ));
                }

                let operation_name = extract_str(span_obj, &["name", "operation_name"])
                    .unwrap_or_else(|| "span".to_string());

                // Pre-check budget before cloning resource_attrs to block quadratic RAM amplification.
                let min_attrs = resource_attrs.len().max(scope_attrs.len());
                if total_attrs.saturating_add(min_attrs) > MAX_OTLP_ATTRIBUTES_PER_REQUEST {
                    return Err(TelemetryError::PayloadTooLarge(format!(
                        "OTLP trace request exceeds maximum of {MAX_OTLP_ATTRIBUTES_PER_REQUEST} total attributes"
                    )));
                }
                let mut attributes = resource_attrs.clone();
                for (k, v) in &scope_attrs {
                    attributes.insert(k.clone(), v.clone());
                }
                for (k, v) in parse_otel_attributes(span_obj.get("attributes")) {
                    attributes.insert(k, v);
                }

                // Preserve OTLP parentSpanId, span kind, start timestamp, status description, and exception events.
                if let Some(parent_id) = extract_str(span_obj, &["parentSpanId", "parent_span_id"])
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty() && !s.chars().all(|c| c == '0'))
                {
                    attributes
                        .entry("parent_span_id".to_string())
                        .or_insert(parent_id);
                }
                if let Some(kind_val) = span_obj.get("kind") {
                    let kind_str = if let Some(n) = kind_val.as_u64() {
                        match n {
                            1 => Some("INTERNAL"),
                            2 => Some("SERVER"),
                            3 => Some("CLIENT"),
                            4 => Some("PRODUCER"),
                            5 => Some("CONSUMER"),
                            _ => None,
                        }
                    } else if let Some(s) = kind_val.as_str() {
                        match s.trim().to_ascii_uppercase().as_str() {
                            "1" | "INTERNAL" | "SPAN_KIND_INTERNAL" => Some("INTERNAL"),
                            "2" | "SERVER" | "SPAN_KIND_SERVER" => Some("SERVER"),
                            "3" | "CLIENT" | "SPAN_KIND_CLIENT" => Some("CLIENT"),
                            "4" | "PRODUCER" | "SPAN_KIND_PRODUCER" => Some("PRODUCER"),
                            "5" | "CONSUMER" | "SPAN_KIND_CONSUMER" => Some("CONSUMER"),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    if let Some(ks) = kind_str {
                        attributes
                            .entry("otel.span_kind".to_string())
                            .or_insert_with(|| ks.to_string());
                    }
                }
                if let Some(status_msg) = span_obj
                    .get("status")
                    .and_then(Value::as_object)
                    .and_then(|st| st.get("message"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    attributes
                        .entry("otel.status_description".to_string())
                        .or_insert_with(|| status_msg.to_string());
                }
                if let Some(events) = span_obj.get("events").and_then(Value::as_array) {
                    if !events.is_empty() {
                        attributes
                            .entry("otel.events_count".to_string())
                            .or_insert_with(|| events.len().to_string());
                        for ev in events {
                            if let Some(ev_obj) = ev.as_object() {
                                let ev_name =
                                    ev_obj.get("name").and_then(Value::as_str).unwrap_or("");
                                let ev_attrs = parse_otel_attributes(ev_obj.get("attributes"));
                                if let Some(exc_msg) = ev_attrs.get("exception.message") {
                                    attributes
                                        .entry("error.message".to_string())
                                        .or_insert_with(|| exc_msg.clone());
                                }
                                if ev_name == "gen_ai.evaluation.result"
                                    || ev_attrs.contains_key("gen_ai.evaluation.name")
                                {
                                    if let Some(name) = ev_attrs.get("gen_ai.evaluation.name") {
                                        if let Some(score) =
                                            ev_attrs.get("gen_ai.evaluation.score.value").or_else(
                                                || ev_attrs.get("gen_ai.evaluation.score.label"),
                                            )
                                        {
                                            attributes.insert(
                                                format!("gen_ai.eval.{}", name.trim()),
                                                score.clone(),
                                            );
                                        }
                                    }
                                }
                                if ev_name.to_ascii_lowercase().contains("guardrail")
                                    || ev_attrs
                                        .get("guardrail.triggered")
                                        .is_some_and(|v| v == "true" || v == "1")
                                {
                                    attributes.insert(
                                        "guardrail.triggered".to_string(),
                                        "true".to_string(),
                                    );
                                }
                            }
                        }
                    }
                }

                let start_ns =
                    extract_u64(span_obj, &["startTimeUnixNano", "start_time_unix_nano"]);
                let end_ns = extract_u64(span_obj, &["endTimeUnixNano", "end_time_unix_nano"]);
                if let Some(s_ns) = start_ns.filter(|&v| v > 0) {
                    attributes
                        .entry("otel.start_epoch_ms".to_string())
                        .or_insert_with(|| (s_ns / 1_000_000).to_string());
                }

                total_attrs = total_attrs.saturating_add(attributes.len());
                if total_attrs > MAX_OTLP_ATTRIBUTES_PER_REQUEST {
                    return Err(TelemetryError::PayloadTooLarge(format!(
                        "OTLP trace request exceeds maximum of {MAX_OTLP_ATTRIBUTES_PER_REQUEST} total attributes"
                    )));
                }

                let http_route =
                    extract_str(span_obj, &["http_route", "httpRoute"]).or_else(|| {
                        attributes
                            .get("http.route")
                            .or_else(|| attributes.get("url.path"))
                            .or_else(|| attributes.get("http.target"))
                            .cloned()
                    });

                let status_code = extract_u16(span_obj, &["status_code", "statusCode"])
                    .or_else(|| {
                        attributes
                            .get("http.response.status_code")
                            .or_else(|| attributes.get("http.status_code"))
                            .and_then(|s| s.parse::<u16>().ok())
                    })
                    .unwrap_or(0);

                let duration_ms = match (start_ns, end_ns) {
                    (Some(s), Some(e)) if e >= s => ((e - s) as f64) / 1_000_000.0,
                    _ => extract_f64(span_obj, &["duration_ms", "durationMs"]).unwrap_or(0.0),
                };

                let otlp_status_err = span_obj
                    .get("status")
                    .and_then(Value::as_object)
                    .is_some_and(|st| {
                        st.get("code").is_some_and(|c| {
                            c.as_u64() == Some(2)
                                || c.as_str().is_some_and(|s| {
                                    s.eq_ignore_ascii_case("STATUS_CODE_ERROR")
                                        || s.eq_ignore_ascii_case("ERROR")
                                        || s == "2"
                                })
                        })
                    });

                let explicit_err = span_obj
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let is_error = explicit_err || otlp_status_err || status_code >= 500;

                let recorded_at_utc = end_ns
                    .or(start_ns)
                    .and_then(nanos_to_rfc3339)
                    .or_else(|| extract_str(span_obj, &["recorded_at_utc"]))
                    .unwrap_or_else(|| now_default.clone());

                out.push(SpanRecord {
                    trace_id,
                    span_id,
                    service_name: service_name.clone(),
                    operation_name,
                    http_route,
                    status_code,
                    duration_ms,
                    is_error,
                    attributes,
                    recorded_at_utc,
                });
            }
        }
    }

    Ok(out)
}

/// Parses an OTLP/JSON `ExportMetricsServiceRequest` (`resourceMetrics -> scopeMetrics -> metrics`)
/// or simplified `Vec<MetricPoint>` / `{"metrics": [...]}` payload.
pub fn parse_otlp_metrics_json(raw: &[u8]) -> Result<Vec<MetricPoint>, TelemetryError> {
    let root: Value = serde_json::from_slice(raw)
        .map_err(|e| TelemetryError::InvalidPayload(format!("invalid metrics JSON: {e}")))?;

    if root.is_array() {
        let metrics = serde_json::from_value::<Vec<MetricPoint>>(root).map_err(|e| {
            TelemetryError::InvalidPayload(format!("invalid MetricPoint array: {e}"))
        })?;
        validate_metrics_batch_bounds(&metrics)?;
        return Ok(metrics);
    }

    let Some(obj) = root.as_object() else {
        return Err(TelemetryError::InvalidPayload(
            "metrics payload must be a JSON object or array".to_string(),
        ));
    };

    if let Some(metrics_val) = obj.get("metrics") {
        let metrics = serde_json::from_value::<Vec<MetricPoint>>(metrics_val.clone())
            .map_err(|e| TelemetryError::InvalidPayload(format!("invalid `metrics` array: {e}")))?;
        validate_metrics_batch_bounds(&metrics)?;
        return Ok(metrics);
    }

    let Some(resource_metrics) = obj
        .get("resourceMetrics")
        .or_else(|| obj.get("resource_metrics"))
        .and_then(Value::as_array)
    else {
        return Err(TelemetryError::InvalidPayload(
            "missing `resourceMetrics` or `metrics` in metrics payload".to_string(),
        ));
    };

    let now_default = now_utc_rfc3339();
    let mut out = Vec::new();
    let mut total_attrs = 0usize;

    for rm in resource_metrics {
        let Some(rm_obj) = rm.as_object() else {
            continue;
        };
        let resource_attrs = extract_resource_attributes(rm_obj.get("resource"));
        let service_name = resource_attrs
            .get("service.name")
            .or_else(|| resource_attrs.get("service_name"))
            .cloned()
            .unwrap_or_else(|| "unknown-service".to_string());

        let Some(scopes) = rm_obj
            .get("scopeMetrics")
            .or_else(|| rm_obj.get("scope_metrics"))
            .or_else(|| rm_obj.get("instrumentationLibraryMetrics"))
            .and_then(Value::as_array)
        else {
            continue;
        };

        for scope in scopes {
            let Some(metrics) = scope
                .as_object()
                .and_then(|s| s.get("metrics"))
                .and_then(Value::as_array)
            else {
                continue;
            };

            for metric_val in metrics {
                let Some(metric_obj) = metric_val.as_object() else {
                    continue;
                };
                let Some(metric_name) = extract_str(metric_obj, &["name", "metric_name"]) else {
                    continue;
                };

                for container_key in ["gauge", "sum"] {
                    if let Some(dps) = metric_obj
                        .get(container_key)
                        .and_then(Value::as_object)
                        .and_then(|c| c.get("dataPoints").or_else(|| c.get("data_points")))
                        .and_then(Value::as_array)
                    {
                        for dp in dps {
                            let Some(dp_obj) = dp.as_object() else {
                                continue;
                            };
                            let Some(value) = extract_f64(
                                dp_obj,
                                &["asDouble", "as_double", "asInt", "as_int", "value"],
                            ) else {
                                continue;
                            };
                            if !value.is_finite() {
                                continue;
                            }
                            let labels = parse_otel_attributes(dp_obj.get("attributes"));
                            let recorded_at_utc =
                                extract_u64(dp_obj, &["timeUnixNano", "time_unix_nano"])
                                    .and_then(nanos_to_rfc3339)
                                    .unwrap_or_else(|| now_default.clone());

                            push_json_metric_point(
                                &mut out,
                                &mut total_attrs,
                                MetricPoint {
                                    service_name: service_name.clone(),
                                    metric_name: metric_name.clone(),
                                    labels,
                                    value,
                                    recorded_at_utc,
                                },
                            )?;
                        }
                    }
                }

                // OTLP/JSON explicit Histogram
                if let Some(dps) = metric_obj
                    .get("histogram")
                    .and_then(Value::as_object)
                    .and_then(|c| c.get("dataPoints").or_else(|| c.get("data_points")))
                    .and_then(Value::as_array)
                {
                    let base_name = metric_name.strip_suffix("_bucket").unwrap_or(&metric_name);
                    let bucket_metric = format!("{base_name}_bucket");
                    let count_metric = format!("{base_name}_count");
                    let sum_metric = format!("{base_name}_sum");

                    for dp in dps {
                        let Some(dp_obj) = dp.as_object() else {
                            continue;
                        };
                        let explicit_bounds =
                            extract_f64_vec(dp_obj, &["explicitBounds", "explicit_bounds"]);
                        let bucket_counts =
                            extract_u64_vec(dp_obj, &["bucketCounts", "bucket_counts"]);
                        if explicit_bounds.len() > MAX_OTLP_HISTOGRAM_BUCKETS
                            || bucket_counts.len() > MAX_OTLP_HISTOGRAM_BUCKETS + 1
                        {
                            return Err(TelemetryError::PayloadTooLarge(format!(
                                "OTLP JSON histogram data point exceeds maximum of {MAX_OTLP_HISTOGRAM_BUCKETS} buckets"
                            )));
                        }

                        let base_labels = parse_otel_attributes(dp_obj.get("attributes"));
                        let recorded_at_utc = extract_u64(
                            dp_obj,
                            &[
                                "timeUnixNano",
                                "time_unix_nano",
                                "startTimeUnixNano",
                                "start_time_unix_nano",
                            ],
                        )
                        .and_then(nanos_to_rfc3339)
                        .unwrap_or_else(|| now_default.clone());
                        let dp_count = extract_u64(dp_obj, &["count"]).unwrap_or_else(|| {
                            bucket_counts
                                .iter()
                                .copied()
                                .fold(0u64, u64::saturating_add)
                        });

                        if !bucket_counts.is_empty() {
                            let mut cumulative_count: u64 = 0;
                            for (idx, &bound) in explicit_bounds.iter().enumerate() {
                                let delta = bucket_counts.get(idx).copied().unwrap_or(0);
                                cumulative_count = cumulative_count.saturating_add(delta);

                                let mut bucket_labels = base_labels.clone();
                                bucket_labels.insert("le".to_string(), format_le_bound(bound));
                                push_json_metric_point(
                                    &mut out,
                                    &mut total_attrs,
                                    MetricPoint {
                                        service_name: service_name.clone(),
                                        metric_name: bucket_metric.clone(),
                                        labels: bucket_labels,
                                        value: cumulative_count as f64,
                                        recorded_at_utc: recorded_at_utc.clone(),
                                    },
                                )?;
                            }

                            let inf_delta = bucket_counts
                                .get(explicit_bounds.len())
                                .copied()
                                .unwrap_or(0);
                            cumulative_count =
                                cumulative_count.saturating_add(inf_delta).max(dp_count);

                            let mut inf_labels = base_labels.clone();
                            inf_labels.insert("le".to_string(), "+Inf".to_string());
                            push_json_metric_point(
                                &mut out,
                                &mut total_attrs,
                                MetricPoint {
                                    service_name: service_name.clone(),
                                    metric_name: bucket_metric.clone(),
                                    labels: inf_labels,
                                    value: cumulative_count as f64,
                                    recorded_at_utc: recorded_at_utc.clone(),
                                },
                            )?;
                        }

                        push_json_metric_point(
                            &mut out,
                            &mut total_attrs,
                            MetricPoint {
                                service_name: service_name.clone(),
                                metric_name: count_metric.clone(),
                                labels: base_labels.clone(),
                                value: dp_count as f64,
                                recorded_at_utc: recorded_at_utc.clone(),
                            },
                        )?;

                        if let Some(sum_val) = extract_f64(dp_obj, &["sum"]) {
                            if sum_val.is_finite() {
                                push_json_metric_point(
                                    &mut out,
                                    &mut total_attrs,
                                    MetricPoint {
                                        service_name: service_name.clone(),
                                        metric_name: sum_metric.clone(),
                                        labels: base_labels,
                                        value: sum_val,
                                        recorded_at_utc,
                                    },
                                )?;
                            }
                        }
                    }
                }

                // OTLP/JSON ExponentialHistogram
                if let Some(dps) = metric_obj
                    .get("exponentialHistogram")
                    .or_else(|| metric_obj.get("exponential_histogram"))
                    .and_then(Value::as_object)
                    .and_then(|c| c.get("dataPoints").or_else(|| c.get("data_points")))
                    .and_then(Value::as_array)
                {
                    let count_metric = format!("{metric_name}_count");
                    let sum_metric = format!("{metric_name}_sum");

                    for dp in dps {
                        let Some(dp_obj) = dp.as_object() else {
                            continue;
                        };
                        let pos_len = dp_obj
                            .get("positive")
                            .and_then(Value::as_object)
                            .and_then(|b| b.get("bucketCounts").or_else(|| b.get("bucket_counts")))
                            .and_then(Value::as_array)
                            .map(Vec::len)
                            .unwrap_or(0);
                        let neg_len = dp_obj
                            .get("negative")
                            .and_then(Value::as_object)
                            .and_then(|b| b.get("bucketCounts").or_else(|| b.get("bucket_counts")))
                            .and_then(Value::as_array)
                            .map(Vec::len)
                            .unwrap_or(0);
                        if pos_len > MAX_OTLP_HISTOGRAM_BUCKETS
                            || neg_len > MAX_OTLP_HISTOGRAM_BUCKETS
                        {
                            return Err(TelemetryError::PayloadTooLarge(format!(
                                "OTLP JSON exponentialHistogram exceeds maximum of {MAX_OTLP_HISTOGRAM_BUCKETS} buckets"
                            )));
                        }

                        let base_labels = parse_otel_attributes(dp_obj.get("attributes"));
                        let recorded_at_utc = extract_u64(
                            dp_obj,
                            &[
                                "timeUnixNano",
                                "time_unix_nano",
                                "startTimeUnixNano",
                                "start_time_unix_nano",
                            ],
                        )
                        .and_then(nanos_to_rfc3339)
                        .unwrap_or_else(|| now_default.clone());
                        let dp_count = extract_u64(dp_obj, &["count"]).unwrap_or(0);

                        push_json_metric_point(
                            &mut out,
                            &mut total_attrs,
                            MetricPoint {
                                service_name: service_name.clone(),
                                metric_name: count_metric.clone(),
                                labels: base_labels.clone(),
                                value: dp_count as f64,
                                recorded_at_utc: recorded_at_utc.clone(),
                            },
                        )?;

                        if let Some(sum_val) = extract_f64(dp_obj, &["sum"]) {
                            if sum_val.is_finite() {
                                push_json_metric_point(
                                    &mut out,
                                    &mut total_attrs,
                                    MetricPoint {
                                        service_name: service_name.clone(),
                                        metric_name: sum_metric.clone(),
                                        labels: base_labels,
                                        value: sum_val,
                                        recorded_at_utc,
                                    },
                                )?;
                            }
                        }
                    }
                }

                // OTLP/JSON Summary
                if let Some(dps) = metric_obj
                    .get("summary")
                    .and_then(Value::as_object)
                    .and_then(|c| c.get("dataPoints").or_else(|| c.get("data_points")))
                    .and_then(Value::as_array)
                {
                    let count_metric = format!("{metric_name}_count");
                    let sum_metric = format!("{metric_name}_sum");

                    for dp in dps {
                        let Some(dp_obj) = dp.as_object() else {
                            continue;
                        };
                        let quantiles = dp_obj
                            .get("quantileValues")
                            .or_else(|| dp_obj.get("quantile_values"))
                            .and_then(Value::as_array);
                        if quantiles.is_some_and(|q| q.len() > MAX_OTLP_HISTOGRAM_BUCKETS) {
                            return Err(TelemetryError::PayloadTooLarge(format!(
                                "OTLP JSON summary exceeds maximum of {MAX_OTLP_HISTOGRAM_BUCKETS} quantiles"
                            )));
                        }

                        let base_labels = parse_otel_attributes(dp_obj.get("attributes"));
                        let recorded_at_utc = extract_u64(
                            dp_obj,
                            &[
                                "timeUnixNano",
                                "time_unix_nano",
                                "startTimeUnixNano",
                                "start_time_unix_nano",
                            ],
                        )
                        .and_then(nanos_to_rfc3339)
                        .unwrap_or_else(|| now_default.clone());

                        if let Some(q_arr) = quantiles {
                            for q_item in q_arr {
                                let Some(q_obj) = q_item.as_object() else {
                                    continue;
                                };
                                let Some(q_val) = extract_f64(q_obj, &["value"]) else {
                                    continue;
                                };
                                let Some(q_num) = extract_f64(q_obj, &["quantile"]) else {
                                    continue;
                                };
                                if !q_val.is_finite() || !q_num.is_finite() {
                                    continue;
                                }
                                let mut q_labels = base_labels.clone();
                                q_labels.insert("quantile".to_string(), format_le_bound(q_num));
                                push_json_metric_point(
                                    &mut out,
                                    &mut total_attrs,
                                    MetricPoint {
                                        service_name: service_name.clone(),
                                        metric_name: metric_name.clone(),
                                        labels: q_labels,
                                        value: q_val,
                                        recorded_at_utc: recorded_at_utc.clone(),
                                    },
                                )?;
                            }
                        }

                        let dp_count = extract_u64(dp_obj, &["count"]).unwrap_or(0);
                        push_json_metric_point(
                            &mut out,
                            &mut total_attrs,
                            MetricPoint {
                                service_name: service_name.clone(),
                                metric_name: count_metric.clone(),
                                labels: base_labels.clone(),
                                value: dp_count as f64,
                                recorded_at_utc: recorded_at_utc.clone(),
                            },
                        )?;

                        if let Some(sum_val) = extract_f64(dp_obj, &["sum"]) {
                            if sum_val.is_finite() {
                                push_json_metric_point(
                                    &mut out,
                                    &mut total_attrs,
                                    MetricPoint {
                                        service_name: service_name.clone(),
                                        metric_name: sum_metric.clone(),
                                        labels: base_labels,
                                        value: sum_val,
                                        recorded_at_utc,
                                    },
                                )?;
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(out)
}

/// Parses an OTLP/JSON `ExportLogsServiceRequest` (`resourceLogs -> scopeLogs -> logRecords`)
/// or simplified `Vec<LogRecord>` / `{"logs": [...]}` payload.
pub fn parse_otlp_logs_json(raw: &[u8]) -> Result<Vec<LogRecord>, TelemetryError> {
    let root: Value = serde_json::from_slice(raw)
        .map_err(|e| TelemetryError::InvalidPayload(format!("invalid logs JSON: {e}")))?;

    if root.is_array() {
        let logs = serde_json::from_value::<Vec<LogRecord>>(root)
            .map_err(|e| TelemetryError::InvalidPayload(format!("invalid LogRecord array: {e}")))?;
        validate_logs_batch_bounds(&logs)?;
        return Ok(logs);
    }

    let Some(obj) = root.as_object() else {
        return Err(TelemetryError::InvalidPayload(
            "logs payload must be a JSON object or array".to_string(),
        ));
    };

    if let Some(logs_val) = obj.get("logs") {
        let logs = serde_json::from_value::<Vec<LogRecord>>(logs_val.clone())
            .map_err(|e| TelemetryError::InvalidPayload(format!("invalid `logs` array: {e}")))?;
        validate_logs_batch_bounds(&logs)?;
        return Ok(logs);
    }

    let Some(resource_logs) = obj
        .get("resourceLogs")
        .or_else(|| obj.get("resource_logs"))
        .and_then(Value::as_array)
    else {
        return Err(TelemetryError::InvalidPayload(
            "missing `resourceLogs` or `logs` in logs payload".to_string(),
        ));
    };

    let now_default = now_utc_rfc3339();
    let mut out = Vec::new();
    let mut total_attrs = 0usize;

    for rl in resource_logs {
        let Some(rl_obj) = rl.as_object() else {
            continue;
        };
        let resource_attrs = extract_resource_attributes(rl_obj.get("resource"));
        let service_name = resource_attrs
            .get("service.name")
            .or_else(|| resource_attrs.get("service_name"))
            .cloned()
            .unwrap_or_else(|| "unknown-service".to_string());

        let Some(scopes) = rl_obj
            .get("scopeLogs")
            .or_else(|| rl_obj.get("scope_logs"))
            .or_else(|| rl_obj.get("instrumentationLibraryLogs"))
            .and_then(Value::as_array)
        else {
            continue;
        };

        for scope in scopes {
            let Some(records) = scope
                .as_object()
                .and_then(|s| s.get("logRecords").or_else(|| s.get("log_records")))
                .and_then(Value::as_array)
            else {
                continue;
            };

            for rec_val in records {
                let Some(rec_obj) = rec_val.as_object() else {
                    continue;
                };
                if out.len() >= MAX_OTLP_RECORDS_PER_REQUEST {
                    return Err(TelemetryError::PayloadTooLarge(format!(
                        "OTLP logs request exceeds maximum of {MAX_OTLP_RECORDS_PER_REQUEST} log records"
                    )));
                }
                let severity_text = extract_str(rec_obj, &["severityText", "severity_text"])
                    .or_else(|| {
                        extract_u64(rec_obj, &["severityNumber", "severity_number"]).map(|n| {
                            if n >= 17 {
                                "ERROR".to_string()
                            } else if n >= 13 {
                                "WARN".to_string()
                            } else if n >= 9 {
                                "INFO".to_string()
                            } else {
                                "DEBUG".to_string()
                            }
                        })
                    })
                    .unwrap_or_else(|| "INFO".to_string());

                let body = rec_obj
                    .get("body")
                    .and_then(any_value_to_string)
                    .unwrap_or_default();

                let trace_id = extract_str(rec_obj, &["traceId", "trace_id"]);
                let attributes = parse_otel_attributes(rec_obj.get("attributes"));
                total_attrs = total_attrs.saturating_add(attributes.len());
                if total_attrs > MAX_OTLP_ATTRIBUTES_PER_REQUEST {
                    return Err(TelemetryError::PayloadTooLarge(format!(
                        "OTLP logs request exceeds maximum of {MAX_OTLP_ATTRIBUTES_PER_REQUEST} total attributes"
                    )));
                }
                let recorded_at_utc = extract_u64(
                    rec_obj,
                    &[
                        "timeUnixNano",
                        "time_unix_nano",
                        "observedTimeUnixNano",
                        "observed_time_unix_nano",
                    ],
                )
                .and_then(nanos_to_rfc3339)
                .unwrap_or_else(|| now_default.clone());

                out.push(LogRecord {
                    service_name: service_name.clone(),
                    severity_text,
                    body,
                    trace_id,
                    attributes,
                    recorded_at_utc,
                });
            }
        }
    }

    Ok(out)
}

fn extract_resource_attributes(resource_val: Option<&Value>) -> BTreeMap<String, String> {
    let Some(res_obj) = resource_val.and_then(Value::as_object) else {
        return BTreeMap::new();
    };
    let mut attrs = parse_otel_attributes(res_obj.get("attributes"));
    if let Some(svc) = extract_str(res_obj, &["service.name", "service_name"]) {
        attrs.entry("service.name".to_string()).or_insert(svc);
    }
    attrs
}

fn parse_otel_attributes(attrs_val: Option<&Value>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    match attrs_val {
        Some(Value::Array(items)) => {
            for item in items {
                let Some(obj) = item.as_object() else {
                    continue;
                };
                let Some(key) = obj.get("key").and_then(Value::as_str).map(str::trim) else {
                    continue;
                };
                if key.is_empty() {
                    continue;
                }
                if let Some(val_str) = obj.get("value").and_then(any_value_to_string) {
                    out.insert(key.to_string(), val_str);
                }
            }
        }
        Some(Value::Object(map)) => {
            for (k, v) in map {
                if let Some(val_str) = any_value_to_string(v) {
                    out.insert(k.clone(), val_str);
                }
            }
        }
        _ => {}
    }
    out
}

fn any_value_to_string(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Null => None,
        Value::Object(obj) => {
            for k in [
                "stringValue",
                "string_value",
                "intValue",
                "int_value",
                "doubleValue",
                "double_value",
                "boolValue",
                "bool_value",
                "bytesValue",
                "bytes_value",
            ] {
                if let Some(inner) = obj.get(k) {
                    return any_value_to_string(inner);
                }
            }
            Some(Value::Object(obj.clone()).to_string())
        }
        Value::Array(arr) => Some(Value::Array(arr.clone()).to_string()),
    }
}

fn extract_str(obj: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(s) = obj.get(*key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn extract_u16(obj: &Map<String, Value>, keys: &[&str]) -> Option<u16> {
    for key in keys {
        let Some(val) = obj.get(*key) else {
            continue;
        };
        if let Some(n) = val.as_u64().and_then(|u| u16::try_from(u).ok()) {
            return Some(n);
        }
        if let Some(n) = val.as_str().and_then(|s| s.trim().parse::<u16>().ok()) {
            return Some(n);
        }
    }
    None
}

fn extract_u64(obj: &Map<String, Value>, keys: &[&str]) -> Option<u64> {
    for key in keys {
        let Some(val) = obj.get(*key) else {
            continue;
        };
        if let Some(n) = val.as_u64() {
            return Some(n);
        }
        if let Some(s) = val.as_str() {
            if let Ok(n) = s.trim().parse::<u64>() {
                return Some(n);
            }
        }
    }
    None
}

fn extract_f64(obj: &Map<String, Value>, keys: &[&str]) -> Option<f64> {
    for key in keys {
        let Some(val) = obj.get(*key) else {
            continue;
        };
        if let Some(f) = val.as_f64() {
            return Some(f);
        }
        if let Some(i) = val.as_i64() {
            return Some(i as f64);
        }
        if let Some(s) = val.as_str() {
            if let Ok(f) = s.trim().parse::<f64>() {
                return Some(f);
            }
        }
    }
    None
}

fn extract_f64_vec(obj: &Map<String, Value>, keys: &[&str]) -> Vec<f64> {
    for key in keys {
        if let Some(arr) = obj.get(*key).and_then(Value::as_array) {
            let mut out = Vec::with_capacity(arr.len());
            for v in arr {
                if let Some(f) = v.as_f64() {
                    out.push(f);
                } else if let Some(i) = v.as_i64() {
                    out.push(i as f64);
                } else if let Some(s) = v.as_str().and_then(|s| s.trim().parse::<f64>().ok()) {
                    out.push(s);
                }
            }
            return out;
        }
    }
    Vec::new()
}

fn extract_u64_vec(obj: &Map<String, Value>, keys: &[&str]) -> Vec<u64> {
    for key in keys {
        if let Some(arr) = obj.get(*key).and_then(Value::as_array) {
            let mut out = Vec::with_capacity(arr.len());
            for v in arr {
                if let Some(n) = v.as_u64() {
                    out.push(n);
                } else if let Some(s) = v.as_str().and_then(|s| s.trim().parse::<u64>().ok()) {
                    out.push(s);
                }
            }
            return out;
        }
    }
    Vec::new()
}

fn nanos_to_rfc3339(nanos: u64) -> Option<String> {
    let i_nanos = i64::try_from(nanos).ok()?;
    let dt = DateTime::<Utc>::from_timestamp_nanos(i_nanos);
    Some(dt.to_rfc3339_opts(SecondsFormat::Millis, true))
}

async fn read_limited_body(body: Incoming) -> Result<Bytes, Box<Response<Full<Bytes>>>> {
    match Limited::new(body, MAX_GATEWAY_BODY_BYTES).collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(err) => {
            if err.downcast_ref::<LengthLimitError>().is_some() {
                Err(Box::new(error_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!("request body exceeds {MAX_GATEWAY_BODY_BYTES} byte limit"),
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

pub(crate) fn parse_query_param(query: Option<&str>, target_key: &str) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (raw_k, raw_v) = pair.split_once('=').unwrap_or((pair, ""));
        if percent_decode(raw_k) == target_key {
            return Some(percent_decode(raw_v));
        }
    }
    None
}

pub(crate) fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Decodes RFC 3986 percent-encoding (`%XX`) in URL path segments while preserving literal `+`
/// characters (unlike `application/x-www-form-urlencoded` query decoding).
pub(crate) fn percent_decode_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn json_response<T: Serialize>(status: StatusCode, payload: &T) -> Response<Full<Bytes>> {
    let bytes = serde_json::to_vec(payload)
        .unwrap_or_else(|_| b"{\"error\":\"serialization failure\"}".to_vec());
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, bytes.len())
        .body(Full::new(Bytes::from(bytes)))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::from_static(b"{}"))))
}

fn error_response(status: StatusCode, message: impl Into<String>) -> Response<Full<Bytes>> {
    json_response(status, &json!({ "error": message.into() }))
}
