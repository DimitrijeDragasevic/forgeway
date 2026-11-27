//! Network-sealed outbound egress stub server returning recorded stubs or HTTP `599`.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::header::{HeaderName, HeaderValue, CONTENT_TYPE};
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_protocol::{sha256_hex, OutboundCall};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::http_client::is_hop_by_hop_or_framing;
use crate::ReplayError;

const SEALED_EGRESS_STATUS: u16 = 599;
const SEALED_EGRESS_BODY: &str = r#"{"error":"makefast_network_sealed_unrecorded_egress"}"#;

#[derive(Debug, Default)]
struct StubQueue {
    indices: Vec<usize>,
    cursor: usize,
}

impl StubQueue {
    fn push(&mut self, idx: usize) {
        self.indices.push(idx);
    }

    /// Consumes the next stub index sequentially, repeating the final stub once exhausted.
    fn next_index(&mut self) -> Option<usize> {
        if self.indices.is_empty() {
            return None;
        }
        let idx = self.indices[self.cursor];
        if self.cursor + 1 < self.indices.len() {
            self.cursor += 1;
        }
        Some(idx)
    }

    /// Keeps secondary queue aligned when the current head was consumed via primary body-hash match.
    fn advance_if_head_matches(&mut self, consumed_idx: usize) {
        if !self.indices.is_empty()
            && self.indices[self.cursor] == consumed_idx
            && self.cursor + 1 < self.indices.len()
        {
            self.cursor += 1;
        }
    }
}

struct StubIndex {
    stubs: Vec<OutboundCall>,
    primary: HashMap<(String, String, String), StubQueue>,
    secondary: HashMap<(String, String), StubQueue>,
}

impl StubIndex {
    fn new(stubs: Vec<OutboundCall>) -> Self {
        let mut primary: HashMap<(String, String, String), StubQueue> = HashMap::new();
        let mut secondary: HashMap<(String, String), StubQueue> = HashMap::new();

        for (idx, stub) in stubs.iter().enumerate() {
            let method = stub.method.trim().to_ascii_uppercase();
            let pq = normalize_path_and_query(&stub.path_and_query);
            let body_sha = stub.request_body_sha256.trim().to_ascii_lowercase();

            primary
                .entry((method.clone(), pq.clone(), body_sha))
                .or_default()
                .push(idx);
            secondary.entry((method, pq)).or_default().push(idx);
        }

        Self {
            stubs,
            primary,
            secondary,
        }
    }

    fn resolve(
        &mut self,
        method: &str,
        path_and_query: &str,
        body_sha256: &str,
    ) -> Option<&OutboundCall> {
        let method_upper = method.to_ascii_uppercase();
        let pq = normalize_path_and_query(path_and_query);
        let sha_lower = body_sha256.to_ascii_lowercase();

        let primary_key = (method_upper.clone(), pq.clone(), sha_lower);
        if let Some(queue) = self.primary.get_mut(&primary_key) {
            if let Some(idx) = queue.next_index() {
                if let Some(sec_queue) = self.secondary.get_mut(&(method_upper, pq)) {
                    sec_queue.advance_if_head_matches(idx);
                }
                return self.stubs.get(idx);
            }
        }

        let secondary_key = (method_upper, pq);
        if let Some(sec_queue) = self.secondary.get_mut(&secondary_key) {
            if let Some(idx) = sec_queue.next_index() {
                return self.stubs.get(idx);
            }
        }

        None
    }
}

fn normalize_path_and_query(pq: &str) -> String {
    if pq.is_empty() {
        "/".to_string()
    } else if pq.starts_with('/') {
        pq.to_string()
    } else {
        format!("/{pq}")
    }
}

struct EgressStubState {
    index: Mutex<StubIndex>,
    matched_calls: AtomicUsize,
    unmatched_blocked_calls: AtomicUsize,
}

/// Handle to a running network-sealed outbound egress stub server.
pub struct EgressStubHandle {
    pub local_addr: SocketAddr,
    state: Arc<EgressStubState>,
    shutdown_tx: Option<watch::Sender<bool>>,
    accept_task: Option<JoinHandle<()>>,
}

impl EgressStubHandle {
    /// Bound local socket address of the stub server.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Total number of outbound calls matched against recorded stubs.
    pub fn matched_calls(&self) -> usize {
        self.state.matched_calls.load(Ordering::Relaxed)
    }

    /// Total number of unrecorded outbound calls blocked with HTTP `599`.
    pub fn unmatched_blocked_calls(&self) -> usize {
        self.state.unmatched_blocked_calls.load(Ordering::Relaxed)
    }

    /// Gracefully stops the stub server listener and closes idle connections.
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

impl Drop for EgressStubHandle {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

/// Starts a network-sealed outbound egress stub server bound to `bind_addr`.
///
/// Incoming requests match first by `(method, path_and_query, request_body_sha256)` and
/// secondarily by `(method, path_and_query)` with sequential queue consumption (repeating the
/// final recorded stub once exhausted). Any unmatched call is rejected with HTTP `599`
/// (`{"error":"makefast_network_sealed_unrecorded_egress"}`).
pub async fn start_egress_stub_server(
    bind_addr: SocketAddr,
    stubs: Vec<OutboundCall>,
) -> Result<EgressStubHandle, ReplayError> {
    let listener = TcpListener::bind(bind_addr).await?;
    let local_addr = listener.local_addr()?;

    let state = Arc::new(EgressStubState {
        index: Mutex::new(StubIndex::new(stubs)),
        matched_calls: AtomicUsize::new(0),
        unmatched_blocked_calls: AtomicUsize::new(0),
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
                            handle_stub_request(st, req)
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

    Ok(EgressStubHandle {
        local_addr,
        state,
        shutdown_tx: Some(shutdown_tx),
        accept_task: Some(accept_task),
    })
}

async fn handle_stub_request(
    state: Arc<EgressStubState>,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let method = req.method().as_str().to_ascii_uppercase();
    let path_and_query = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str().to_string())
        .unwrap_or_else(|| "/".to_string());

    let body_bytes = match req.into_body().collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(_) => Bytes::new(),
    };
    let body_sha256 = sha256_hex(&body_bytes);

    let matched = {
        let mut guard = state.index.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .resolve(&method, &path_and_query, &body_sha256)
            .cloned()
    };

    if let Some(stub) = matched {
        state.matched_calls.fetch_add(1, Ordering::Relaxed);
        let status = StatusCode::from_u16(stub.status).unwrap_or(StatusCode::OK);
        let mut builder = Response::builder().status(status);
        if let Some(hdr_map) = builder.headers_mut() {
            for (k, v) in &stub.response_headers {
                let lower = k.to_ascii_lowercase();
                if is_hop_by_hop_or_framing(&lower) {
                    continue;
                }
                if let (Ok(hn), Ok(hv)) = (
                    HeaderName::from_bytes(lower.as_bytes()),
                    HeaderValue::from_str(v),
                ) {
                    hdr_map.insert(hn, hv);
                }
            }
        }

        let resp = builder
            .body(Full::new(Bytes::from(stub.response_body_utf8)))
            .unwrap_or_else(|_| sealed_599_response());
        Ok(resp)
    } else {
        state
            .unmatched_blocked_calls
            .fetch_add(1, Ordering::Relaxed);
        Ok(sealed_599_response())
    }
}

fn sealed_599_response() -> Response<Full<Bytes>> {
    let status = StatusCode::from_u16(SEALED_EGRESS_STATUS).expect("599 is valid HTTP status");
    let mut resp = Response::new(Full::new(Bytes::from_static(SEALED_EGRESS_BODY.as_bytes())));
    *resp.status_mut() = status;
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    resp
}
