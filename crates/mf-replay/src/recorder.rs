//! Live async HTTP/1.1 recording reverse proxy.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::header::{HeaderName, HeaderValue, CONTENT_TYPE};
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_protocol::{
    now_utc_rfc3339, sha256_hex, HttpMessage, OutboundCall, RecordedExchange, ReplayCorpus,
};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::http_client::{
    extract_connection_nominated_from_pairs, header_map_to_btree, is_hop_by_hop_or_framing,
    send_http1_request_with_tls, ParsedOrigin, MAX_HTTP_BODY_BYTES,
};
use crate::scrub::{scrub_body_text, scrub_headers, scrub_path_and_query};
use crate::ReplayError;

const SQL_QUERIES_HEADER: &str = "x-mf-sql-queries";

/// Callback hook invoked at the end of each recorded inbound HTTP exchange to drain
/// any captured [`OutboundCall`] entries observed by an attached egress proxy/stand-in.
pub type OutboundCallsHook = Arc<dyn Fn() -> Vec<OutboundCall> + Send + Sync>;

struct StandinLogCursor {
    path: PathBuf,
    byte_offset: usize,
}

struct RecorderState {
    upstream: ParsedOrigin,
    extra_ca_pem: Option<Vec<u8>>,
    scrub_pii: bool,
    seq: AtomicU64,
    exchanges: Mutex<Vec<RecordedExchange>>,
    outbound_hook: Mutex<Option<OutboundCallsHook>>,
    standin_log: Mutex<Option<StandinLogCursor>>,
}

/// Handle to a running HTTP/1.1 recording reverse proxy.
pub struct RecordingProxyHandle {
    pub local_addr: SocketAddr,
    scrub_pii: bool,
    state: Arc<RecorderState>,
    shutdown_tx: Option<watch::Sender<bool>>,
    accept_task: Option<JoinHandle<()>>,
}

impl RecordingProxyHandle {
    /// Bound local socket address of the proxy listener.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Attaches a live callback hook that drains outbound egress calls captured
    /// during each recorded inbound HTTP exchange into `RecordedExchange::outbound_calls`.
    pub fn set_outbound_calls_hook(&self, hook: OutboundCallsHook) {
        let mut guard = self
            .state
            .outbound_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = Some(hook);
    }

    /// Attaches an egress stand-in/proxy JSONL log file (such as `egress-log.jsonl`
    /// written by `mf-fork::standin`) so newly appended entries during each exchange
    /// automatically populate `RecordedExchange::outbound_calls`.
    pub fn attach_standin_egress_log(&self, log_path: impl Into<PathBuf>) {
        let path = log_path.into();
        let initial_offset = std::fs::metadata(&path)
            .map(|m| m.len() as usize)
            .unwrap_or(0);
        let mut guard = self
            .state
            .standin_log
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = Some(StandinLogCursor {
            path,
            byte_offset: initial_offset,
        });
    }

    /// Appends captured [`OutboundCall`] records to an already-recorded exchange by ID
    /// (applying PII scrubbing when the proxy was started with `scrub_pii = true`).
    /// Returns `true` if `exchange_id` was found.
    pub fn record_outbound_calls_for_exchange(
        &self,
        exchange_id: &str,
        calls: Vec<OutboundCall>,
    ) -> bool {
        let scrubbed = if self.scrub_pii {
            calls.into_iter().map(scrub_outbound_call).collect()
        } else {
            calls
        };
        let mut guard = self
            .state
            .exchanges
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(ex) = guard.iter_mut().find(|e| e.exchange_id == exchange_id) {
            ex.outbound_calls.extend(scrubbed);
            true
        } else {
            false
        }
    }

    /// Parses outbound call entries from a stand-in/proxy JSONL log file and attaches
    /// them to `exchange_id`, returning the number of outbound calls attached.
    pub fn attach_standin_log_entries(
        &self,
        exchange_id: &str,
        log_path: &Path,
    ) -> Result<usize, ReplayError> {
        let raw = std::fs::read_to_string(log_path)?;
        let calls = parse_egress_log_lines(&raw);
        let count = calls.len();
        if !self.record_outbound_calls_for_exchange(exchange_id, calls) {
            return Err(ReplayError::InvalidInput(format!(
                "recorded exchange `{exchange_id}` not found"
            )));
        }
        Ok(count)
    }

    /// Snapshots all recorded exchanges captured so far into a [`ReplayCorpus`].
    pub fn snapshot_corpus(&self, corpus_id: &str) -> ReplayCorpus {
        let exchanges = self
            .state
            .exchanges
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        ReplayCorpus {
            corpus_id: corpus_id.to_string(),
            created_at_utc: now_utc_rfc3339(),
            pii_scrubbed: self.scrub_pii,
            exchanges,
        }
    }

    /// Gracefully stops the proxy listener and closes idle connections.
    pub fn shutdown(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(handle) = self.accept_task.take() {
            handle.abort();
        }
    }
}

impl Drop for RecordingProxyHandle {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

/// Starts a live async HTTP/1.1 recording reverse proxy bound to `bind_addr` that forwards
/// requests to `upstream_origin` (`http://` or `https://`) and records every inbound/response exchange.
pub async fn start_recording_proxy(
    bind_addr: SocketAddr,
    upstream_origin: String,
    scrub_pii: bool,
) -> Result<RecordingProxyHandle, ReplayError> {
    start_recording_proxy_with_tls(bind_addr, upstream_origin, scrub_pii, None).await
}

/// Starts a live async HTTP/1.1 recording reverse proxy bound to `bind_addr` that forwards
/// requests to `upstream_origin` (`http://` or `https://`) with an optional custom CA PEM
/// bundle for strict TLS verification of self-signed/corporate upstreams.
pub async fn start_recording_proxy_with_tls(
    bind_addr: SocketAddr,
    upstream_origin: String,
    scrub_pii: bool,
    extra_ca_pem: Option<Vec<u8>>,
) -> Result<RecordingProxyHandle, ReplayError> {
    let upstream = ParsedOrigin::parse(&upstream_origin)?;
    if upstream.use_tls {
        // Validate TLS configuration eagerly at startup rather than failing per request.
        let _ = crate::http_client::build_tls_client_config(extra_ca_pem.as_deref())?;
    }
    let listener = TcpListener::bind(bind_addr).await?;
    let local_addr = listener.local_addr()?;

    let state = Arc::new(RecorderState {
        upstream,
        extra_ca_pem,
        scrub_pii,
        seq: AtomicU64::new(1),
        exchanges: Mutex::new(Vec::new()),
        outbound_hook: Mutex::new(None),
        standin_log: Mutex::new(None),
    });

    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let accept_state = Arc::clone(&state);

    let accept_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                accept_res = listener.accept() => {
                    let (stream, _) = match accept_res {
                        Ok(pair) => pair,
                        Err(_) => continue,
                    };
                    let _ = stream.set_nodelay(true);
                    let conn_state = Arc::clone(&accept_state);
                    let mut conn_shutdown_rx = shutdown_rx.clone();

                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req| {
                            let st = Arc::clone(&conn_state);
                            handle_proxy_request(st, req)
                        });
                        let conn = hyper::server::conn::http1::Builder::new()
                            .serve_connection(io, svc);
                        tokio::pin!(conn);
                        tokio::select! {
                            _ = &mut conn => {}
                            _ = conn_shutdown_rx.changed() => {
                                conn.as_mut().graceful_shutdown();
                                let _ = conn.await;
                            }
                        }
                    });
                }
            }
        }
    });

    Ok(RecordingProxyHandle {
        local_addr,
        scrub_pii,
        state,
        shutdown_tx: Some(shutdown_tx),
        accept_task: Some(accept_task),
    })
}

async fn handle_proxy_request(
    state: Arc<RecorderState>,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let method = req.method().as_str().to_ascii_uppercase();
    let path_and_query = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str().to_string())
        .unwrap_or_else(|| "/".to_string());
    let raw_req_headers = header_map_to_btree(req.headers());

    let req_body_bytes = match http_body_util::Limited::new(req.into_body(), MAX_HTTP_BODY_BYTES)
        .collect()
        .await
    {
        Ok(collected) => collected.to_bytes(),
        Err(err) => {
            let body = serde_json::json!({
                "error": "makefast_recorder_body_read_failed",
                "detail": err.to_string(),
            })
            .to_string();
            return Ok(json_error_response(StatusCode::BAD_REQUEST, body));
        }
    };

    let upstream_resp = match send_http1_request_with_tls(
        &state.upstream,
        &method,
        &path_and_query,
        &raw_req_headers,
        req_body_bytes.clone(),
        state.extra_ca_pem.as_deref(),
    )
    .await
    {
        Ok(resp) => resp,
        Err(err) => {
            let body = serde_json::json!({
                "error": "makefast_recorder_upstream_failed",
                "detail": err.to_string(),
            })
            .to_string();
            return Ok(json_error_response(StatusCode::BAD_GATEWAY, body));
        }
    };

    let sql_query_count = upstream_resp
        .headers
        .get(SQL_QUERIES_HEADER)
        .and_then(|v| v.trim().parse::<u64>().ok());

    let recorded_req_headers: BTreeMap<String, String> = if state.scrub_pii {
        scrub_headers(&raw_req_headers)
    } else {
        raw_req_headers
    };

    let recorded_resp_headers: BTreeMap<String, String> = if state.scrub_pii {
        scrub_headers(&upstream_resp.headers)
    } else {
        upstream_resp.headers.clone()
    };

    let recorded_path = if state.scrub_pii {
        scrub_path_and_query(&path_and_query)
    } else {
        path_and_query
    };

    let mut inbound_request = HttpMessage {
        method: Some(method),
        path: Some(recorded_path),
        status: None,
        headers: recorded_req_headers,
        body_utf8: String::new(),
    };
    populate_recorded_body(&mut inbound_request, &req_body_bytes, state.scrub_pii);

    let mut recorded_response = HttpMessage {
        method: None,
        path: None,
        status: Some(upstream_resp.status),
        headers: recorded_resp_headers,
        body_utf8: String::new(),
    };
    populate_recorded_body(&mut recorded_response, &upstream_resp.body, state.scrub_pii);

    let mut outbound_calls = drain_attached_outbound_calls(&state);
    if state.scrub_pii {
        outbound_calls = outbound_calls
            .into_iter()
            .map(scrub_outbound_call)
            .collect();
    }

    let seq_num = state.seq.fetch_add(1, Ordering::Relaxed);
    let exchange = RecordedExchange {
        exchange_id: format!("ex-{seq_num:06}"),
        recorded_at_utc: now_utc_rfc3339(),
        inbound_request,
        recorded_response,
        outbound_calls,
        sql_query_count,
    };

    state
        .exchanges
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(exchange);

    let status = StatusCode::from_u16(upstream_resp.status).unwrap_or(StatusCode::OK);
    let mut resp_builder = Response::builder().status(status);
    let nominated = extract_connection_nominated_from_pairs(&upstream_resp.raw_headers);
    if let Some(hdr_map) = resp_builder.headers_mut() {
        for (k, v) in &upstream_resp.raw_headers {
            if is_hop_by_hop_or_framing(k) || nominated.contains(k) {
                continue;
            }
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                hdr_map.append(hn, hv);
            }
        }
    }

    let response = resp_builder
        .body(Full::new(upstream_resp.body))
        .unwrap_or_else(|_| {
            json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                r#"{"error":"makefast_recorder_response_build_failed"}"#.to_string(),
            )
        });
    Ok(response)
}

fn drain_attached_outbound_calls(state: &RecorderState) -> Vec<OutboundCall> {
    let mut calls = Vec::new();
    if let Some(hook) = state
        .outbound_hook
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .cloned()
    {
        calls.extend(hook());
    }

    if let Some(cursor) = state
        .standin_log
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
    {
        if let Ok(bytes) = std::fs::read(&cursor.path) {
            if bytes.len() > cursor.byte_offset {
                let slice = &bytes[cursor.byte_offset..];
                let text = String::from_utf8_lossy(slice);
                calls.extend(parse_egress_log_lines(&text));
                cursor.byte_offset = bytes.len();
            }
        }
    }

    calls
}

fn parse_egress_log_lines(raw: &str) -> Vec<OutboundCall> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(call) = serde_json::from_str::<OutboundCall>(trimmed) {
            out.push(call);
            continue;
        }
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
            let Some(host) = val.get("host").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let method = val
                .get("method")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("GET")
                .to_ascii_uppercase();
            let path = val
                .get("path")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("/")
                .to_string();
            let status = val
                .get("status")
                .and_then(serde_json::Value::as_u64)
                .and_then(|s| u16::try_from(s).ok())
                .unwrap_or(200);
            let target_origin = if host.contains("://") {
                host.to_string()
            } else {
                format!("https://{host}")
            };
            let req_sha = val
                .get("request_body_sha256")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| sha256_hex(b""));
            let response_body_utf8 = val
                .get("response_body_utf8")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut call = OutboundCall {
                target_origin,
                method,
                path_and_query: path,
                request_body_sha256: req_sha,
                status,
                response_headers: BTreeMap::new(),
                response_body_utf8,
            };
            if let Some(b64) = val
                .get("response_body_base64")
                .and_then(serde_json::Value::as_str)
            {
                if let Some(decoded) = mf_protocol::decode_base64(b64) {
                    call.set_response_body_bytes_base64(&decoded);
                }
            }
            out.push(call);
        }
    }
    out
}

fn populate_recorded_body(msg: &mut HttpMessage, raw_bytes: &[u8], scrub_pii: bool) {
    match std::str::from_utf8(raw_bytes) {
        Ok(utf8_text) => {
            if scrub_pii {
                msg.body_utf8 = scrub_body_text(utf8_text);
            } else {
                msg.body_utf8 = utf8_text.to_string();
            }
        }
        Err(_) => {
            // Preserve non-UTF-8 binary payloads bit-for-bit without U+FFFD corruption.
            msg.set_body_bytes(raw_bytes);
        }
    }
}

fn scrub_outbound_call(mut call: OutboundCall) -> OutboundCall {
    call.path_and_query = scrub_path_and_query(&call.path_and_query);
    call.response_headers = scrub_headers(&call.response_headers);
    if !call.is_binary_response_body() {
        call.response_body_utf8 = scrub_body_text(&call.response_body_utf8);
    }
    call
}

fn json_error_response(status: StatusCode, body: String) -> Response<Full<Bytes>> {
    let mut resp = Response::new(Full::new(Bytes::from(body)));
    *resp.status_mut() = status;
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    resp
}
