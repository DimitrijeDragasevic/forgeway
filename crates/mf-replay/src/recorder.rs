//! Live async HTTP/1.1 recording reverse proxy.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::header::{HeaderName, HeaderValue, CONTENT_TYPE};
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_protocol::{now_utc_rfc3339, HttpMessage, RecordedExchange, ReplayCorpus};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::http_client::{
    header_map_to_btree, is_hop_by_hop_or_framing, send_http1_request, ParsedOrigin,
};
use crate::scrub::scrub_headers;
use crate::ReplayError;

const SQL_QUERIES_HEADER: &str = "x-mf-sql-queries";

struct RecorderState {
    upstream: ParsedOrigin,
    scrub_pii: bool,
    seq: AtomicU64,
    exchanges: Mutex<Vec<RecordedExchange>>,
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
/// requests to `upstream_origin` and records every inbound/response exchange.
pub async fn start_recording_proxy(
    bind_addr: SocketAddr,
    upstream_origin: String,
    scrub_pii: bool,
) -> Result<RecordingProxyHandle, ReplayError> {
    let upstream = ParsedOrigin::parse(&upstream_origin)?;
    let listener = TcpListener::bind(bind_addr).await?;
    let local_addr = listener.local_addr()?;

    let state = Arc::new(RecorderState {
        upstream,
        scrub_pii,
        seq: AtomicU64::new(1),
        exchanges: Mutex::new(Vec::new()),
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

    let req_body_bytes = match http_body_util::Limited::new(req.into_body(), 16 * 1024 * 1024)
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

    let req_body_utf8 = String::from_utf8_lossy(&req_body_bytes).into_owned();

    let upstream_resp = match send_http1_request(
        &state.upstream,
        &method,
        &path_and_query,
        &raw_req_headers,
        req_body_bytes,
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

    let resp_body_utf8 = String::from_utf8_lossy(&upstream_resp.body).into_owned();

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
        crate::scrub::scrub_path_and_query(&path_and_query)
    } else {
        path_and_query
    };
    let recorded_req_body = if state.scrub_pii {
        crate::scrub::scrub_body_text(&req_body_utf8)
    } else {
        req_body_utf8
    };
    let recorded_resp_body = if state.scrub_pii {
        crate::scrub::scrub_body_text(&resp_body_utf8)
    } else {
        resp_body_utf8
    };

    let seq_num = state.seq.fetch_add(1, Ordering::Relaxed);
    let exchange = RecordedExchange {
        exchange_id: format!("ex-{seq_num:06}"),
        recorded_at_utc: now_utc_rfc3339(),
        inbound_request: HttpMessage {
            method: Some(method),
            path: Some(recorded_path),
            status: None,
            headers: recorded_req_headers,
            body_utf8: recorded_req_body,
        },
        recorded_response: HttpMessage {
            method: None,
            path: None,
            status: Some(upstream_resp.status),
            headers: recorded_resp_headers,
            body_utf8: recorded_resp_body,
        },
        outbound_calls: Vec::new(),
        sql_query_count,
    };

    state
        .exchanges
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(exchange);

    let status = StatusCode::from_u16(upstream_resp.status).unwrap_or(StatusCode::OK);
    let mut resp_builder = Response::builder().status(status);
    if let Some(hdr_map) = resp_builder.headers_mut() {
        for (k, v) in &upstream_resp.headers {
            if is_hop_by_hop_or_framing(k) {
                continue;
            }
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                hdr_map.insert(hn, hv);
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

fn json_error_response(status: StatusCode, body: String) -> Response<Full<Bytes>> {
    let mut resp = Response::new(Full::new(Bytes::from(body)));
    *resp.status_mut() = status;
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    resp
}
