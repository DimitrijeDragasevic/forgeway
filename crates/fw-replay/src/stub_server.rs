//! Network-sealed outbound egress stub server returning recorded stubs or HTTP `599`.

use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use fw_protocol::{sha256_hex, OutboundCall};
use http::header::{HeaderName, HeaderValue, CONTENT_TYPE, HOST};
use http::{Method, Request, Response, StatusCode, Uri};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use rcgen::{BasicConstraints, Certificate, CertificateParams, DistinguishedName, IsCa, KeyPair};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;

use crate::http_client::{
    extract_connection_nominated_from_btree, is_hop_by_hop_or_framing, MAX_HTTP_BODY_BYTES,
};
use crate::ReplayError;

const SEALED_EGRESS_STATUS: u16 = 599;
const SEALED_EGRESS_BODY: &str = r#"{"error":"forgeway_network_sealed_unrecorded_egress"}"#;
const TARGET_ORIGIN_HEADER: &str = "x-forgeway-target-origin";
const MAX_CACHED_LEAF_CERTS: usize = 256;

struct StubCaMaterial {
    ca_cert: Certificate,
    ca_key: KeyPair,
    ca_cert_pem: String,
    ca_cert_der: Vec<u8>,
}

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
    host_primary: HashMap<(String, String, String, String), StubQueue>,
    host_secondary: HashMap<(String, String, String), StubQueue>,
    wildcard_primary: HashMap<(String, String, String), StubQueue>,
    wildcard_secondary: HashMap<(String, String), StubQueue>,
    primary: HashMap<(String, String, String), StubQueue>,
    secondary: HashMap<(String, String), StubQueue>,
}

impl StubIndex {
    fn new(stubs: Vec<OutboundCall>) -> Self {
        let mut host_primary: HashMap<(String, String, String, String), StubQueue> = HashMap::new();
        let mut host_secondary: HashMap<(String, String, String), StubQueue> = HashMap::new();
        let mut wildcard_primary: HashMap<(String, String, String), StubQueue> = HashMap::new();
        let mut wildcard_secondary: HashMap<(String, String), StubQueue> = HashMap::new();
        let mut primary: HashMap<(String, String, String), StubQueue> = HashMap::new();
        let mut secondary: HashMap<(String, String), StubQueue> = HashMap::new();

        for (idx, stub) in stubs.iter().enumerate() {
            let method = stub.method.trim().to_ascii_uppercase();
            let pq = normalize_path_and_query(&stub.path_and_query);
            let body_sha = stub.request_body_sha256.trim().to_ascii_lowercase();

            if let Some(origin_host) = normalize_origin_host(&stub.target_origin) {
                host_primary
                    .entry((
                        origin_host.clone(),
                        method.clone(),
                        pq.clone(),
                        body_sha.clone(),
                    ))
                    .or_default()
                    .push(idx);
                host_secondary
                    .entry((origin_host, method.clone(), pq.clone()))
                    .or_default()
                    .push(idx);
            } else {
                wildcard_primary
                    .entry((method.clone(), pq.clone(), body_sha.clone()))
                    .or_default()
                    .push(idx);
                wildcard_secondary
                    .entry((method.clone(), pq.clone()))
                    .or_default()
                    .push(idx);
            }

            primary
                .entry((method.clone(), pq.clone(), body_sha))
                .or_default()
                .push(idx);
            secondary.entry((method, pq)).or_default().push(idx);
        }

        Self {
            stubs,
            host_primary,
            host_secondary,
            wildcard_primary,
            wildcard_secondary,
            primary,
            secondary,
        }
    }

    fn resolve(
        &mut self,
        request_host: Option<&str>,
        allow_host_agnostic_fallback: bool,
        method: &str,
        path_and_query: &str,
        body_sha256: &str,
    ) -> Option<&OutboundCall> {
        let method_upper = method.to_ascii_uppercase();
        let pq = normalize_path_and_query(path_and_query);
        let sha_lower = body_sha256.to_ascii_lowercase();
        let is_mutating = matches!(method_upper.as_str(), "POST" | "PUT" | "PATCH" | "DELETE");

        // For mutating HTTP methods (POST, PUT, PATCH, DELETE), require an explicit
        // target origin AND exact request body SHA-256 match. Never fall back to
        // body-blind secondary queues or host-agnostic matching so unrecorded mutations
        // fail closed with HTTP 599.
        if is_mutating {
            if allow_host_agnostic_fallback {
                return None;
            }
            let host = request_host?;
            let host_primary_key = (
                host.to_string(),
                method_upper.clone(),
                pq.clone(),
                sha_lower,
            );
            if let Some(queue) = self.host_primary.get_mut(&host_primary_key) {
                if let Some(idx) = queue.next_index() {
                    if let Some(sec_queue) = self.host_secondary.get_mut(&(
                        host.to_string(),
                        method_upper.clone(),
                        pq.clone(),
                    )) {
                        sec_queue.advance_if_head_matches(idx);
                    }
                    if let Some(sec_queue) = self.secondary.get_mut(&(method_upper, pq)) {
                        sec_queue.advance_if_head_matches(idx);
                    }
                    return self.stubs.get(idx);
                }
            }
            return None;
        }

        // 1. Prefer exact target_origin / Host matching so different external APIs sharing a path
        //    never collide.
        if let Some(host) = request_host {
            let host_primary_key = (
                host.to_string(),
                method_upper.clone(),
                pq.clone(),
                sha_lower.clone(),
            );
            if let Some(queue) = self.host_primary.get_mut(&host_primary_key) {
                if let Some(idx) = queue.next_index() {
                    if let Some(sec_queue) = self.host_secondary.get_mut(&(
                        host.to_string(),
                        method_upper.clone(),
                        pq.clone(),
                    )) {
                        sec_queue.advance_if_head_matches(idx);
                    }
                    if let Some(sec_queue) =
                        self.secondary.get_mut(&(method_upper.clone(), pq.clone()))
                    {
                        sec_queue.advance_if_head_matches(idx);
                    }
                    return self.stubs.get(idx);
                }
            }

            let host_secondary_key = (host.to_string(), method_upper.clone(), pq.clone());
            if let Some(sec_queue) = self.host_secondary.get_mut(&host_secondary_key) {
                if let Some(idx) = sec_queue.next_index() {
                    if let Some(all_sec) =
                        self.secondary.get_mut(&(method_upper.clone(), pq.clone()))
                    {
                        all_sec.advance_if_head_matches(idx);
                    }
                    return self.stubs.get(idx);
                }
            }
        }

        // 2. Fall back to stubs recorded with an empty target_origin (host-agnostic stubs).
        let wildcard_primary_key = (method_upper.clone(), pq.clone(), sha_lower.clone());
        if let Some(queue) = self.wildcard_primary.get_mut(&wildcard_primary_key) {
            if let Some(idx) = queue.next_index() {
                if let Some(sec_queue) = self
                    .wildcard_secondary
                    .get_mut(&(method_upper.clone(), pq.clone()))
                {
                    sec_queue.advance_if_head_matches(idx);
                }
                if let Some(all_sec) = self.secondary.get_mut(&(method_upper.clone(), pq.clone())) {
                    all_sec.advance_if_head_matches(idx);
                }
                return self.stubs.get(idx);
            }
        }

        let wildcard_secondary_key = (method_upper.clone(), pq.clone());
        if let Some(sec_queue) = self.wildcard_secondary.get_mut(&wildcard_secondary_key) {
            if let Some(idx) = sec_queue.next_index() {
                if let Some(all_sec) = self.secondary.get_mut(&(method_upper.clone(), pq.clone())) {
                    all_sec.advance_if_head_matches(idx);
                }
                return self.stubs.get(idx);
            }
        }

        // 3. When the request was addressed directly to the local stub listener (no virtual Host
        //    or explicit target origin), allow matching against all recorded stubs by
        //    (method, path, body_sha256) then (method, path).
        if request_host.is_none() || allow_host_agnostic_fallback {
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
        }

        None
    }
}

fn normalize_origin_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let (has_scheme, candidate) = if trimmed.contains("://") {
        (true, trimmed.to_string())
    } else {
        (false, format!("http://{trimmed}"))
    };

    let uri: Uri = candidate.parse().ok()?;
    let host = uri.host()?.to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }

    let scheme = if has_scheme {
        uri.scheme_str().map(|s| s.to_ascii_lowercase())
    } else {
        None
    };

    let port = uri.port_u16().filter(|p| {
        !matches!(
            (scheme.as_deref(), *p),
            (Some("http"), 80) | (Some("https"), 443) | (None, 80 | 443)
        )
    });

    match port {
        Some(p) => Some(format!("{host}:{p}")),
        None => Some(host),
    }
}

fn is_stub_server_local_host(host: &str, local_addr: SocketAddr) -> bool {
    let lower = host.trim().to_ascii_lowercase();
    let port = local_addr.port();
    lower == local_addr.to_string().to_ascii_lowercase()
        || lower == format!("127.0.0.1:{port}")
        || lower == format!("localhost:{port}")
        || lower == format!("[::1]:{port}")
}

fn extract_request_target_host(
    req: &Request<Incoming>,
    local_addr: SocketAddr,
    tunnel_origin: Option<&str>,
) -> (Option<String>, bool) {
    if let Some(origin_hdr) = req
        .headers()
        .get(TARGET_ORIGIN_HEADER)
        .and_then(|v| v.to_str().ok())
    {
        if let Some(host) = normalize_origin_host(origin_hdr) {
            return (Some(host), false);
        }
    }

    if let Some(tunnel) = tunnel_origin {
        if let Some(host) = normalize_origin_host(tunnel) {
            return (Some(host), false);
        }
    }

    if let Some(authority) = req.uri().authority() {
        if let Some(host) = normalize_origin_host(authority.as_str()) {
            return (Some(host), false);
        }
    }

    if let Some(host_hdr) = req.headers().get(HOST).and_then(|v| v.to_str().ok()) {
        let is_local = is_stub_server_local_host(host_hdr, local_addr);
        return (normalize_origin_host(host_hdr), is_local);
    }

    (None, true)
}

fn extract_connect_host(authority: &str) -> String {
    let trimmed = authority.trim();
    if trimmed.is_empty() {
        return "unknown.invalid".to_string();
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            let inner = &rest[..end];
            if !inner.is_empty() {
                return inner.to_string();
            }
        }
        return "unknown.invalid".to_string();
    }
    if trimmed.matches(':').count() == 1 {
        let host = trimmed.split(':').next().unwrap_or("").trim();
        if !host.is_empty() {
            return host.to_string();
        }
        return "unknown.invalid".to_string();
    }
    trimmed.to_string()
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

/// Options configuring outbound egress stub matching and cassette replay.
#[derive(Debug, Clone, Default)]
pub struct EgressStubOptions {
    /// When `true`, JSON POST/PUT/PATCH requests that miss exact SHA-256 matching retry
    /// against a canonicalized JSON SHA-256 (volatile keys stripped, object keys sorted).
    pub canonical_json_matching: bool,
}

const VOLATILE_JSON_KEYS: &[&str] = &[
    "timestamp",
    "created_at",
    "updated_at",
    "request_id",
    "req_id",
    "trace_id",
    "span_id",
    "idempotency_key",
    "nonce",
    "session_id",
    "client_request_id",
    "x-request-id",
    "x_request_id",
];

pub(crate) fn canonicalize_json_value(val: serde_json::Value) -> serde_json::Value {
    match val {
        serde_json::Value::Object(map) => {
            let mut sorted: BTreeMap<String, serde_json::Value> = BTreeMap::new();
            for (k, v) in map {
                if VOLATILE_JSON_KEYS
                    .iter()
                    .any(|vk| vk.eq_ignore_ascii_case(k.as_str()))
                {
                    continue;
                }
                sorted.insert(k, canonicalize_json_value(v));
            }
            let mut out = serde_json::Map::new();
            for (k, v) in sorted {
                out.insert(k, v);
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.into_iter().map(canonicalize_json_value).collect())
        }
        other => other,
    }
}

/// Computes a deterministic SHA-256 hash of a JSON payload after stripping volatile request
/// keys (`timestamp`, `request_id`, `trace_id`, etc.) and sorting object keys.
pub fn canonical_json_sha256(raw: &[u8]) -> Option<String> {
    let parsed: serde_json::Value = serde_json::from_slice(raw).ok()?;
    let canonical = canonicalize_json_value(parsed);
    let bytes = serde_json::to_vec(&canonical).ok()?;
    Some(sha256_hex(&bytes))
}

struct EgressStubState {
    local_addr: SocketAddr,
    index: Mutex<StubIndex>,
    options: EgressStubOptions,
    matched_calls: AtomicUsize,
    unmatched_blocked_calls: AtomicUsize,
    ca: StubCaMaterial,
    leaf_tls_cache: Mutex<HashMap<String, TlsAcceptor>>,
}

/// Handle to a running network-sealed outbound egress stub server.
pub struct EgressStubHandle {
    pub local_addr: SocketAddr,
    ca_cert_pem: String,
    state: Arc<EgressStubState>,
    shutdown_tx: Option<watch::Sender<bool>>,
    accept_task: Option<JoinHandle<()>>,
}

impl EgressStubHandle {
    /// Bound local socket address of the stub server.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// PEM-encoded ephemeral root CA certificate used to terminate HTTPS `CONNECT`
    /// tunnels on this egress stub server.
    pub fn ca_cert_pem(&self) -> &str {
        &self.ca_cert_pem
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
/// Incoming requests match first by normalized `target_origin` / `Host` (or
/// `x-forgeway-target-origin` / absolute URI authority) together with
/// `(method, path_and_query, request_body_sha256)` and secondarily by
/// `(target_origin, method, path_and_query)` so two external APIs sharing a path never collide.
/// Stubs with an empty `target_origin` act as host-agnostic fallbacks, and direct calls
/// addressed to the stub listener's own loopback `Host` also fall back to host-agnostic
/// `(method, path_and_query, request_body_sha256)` / `(method, path_and_query)` matching.
/// Any unmatched call is rejected with HTTP `599`
/// (`{"error":"forgeway_network_sealed_unrecorded_egress"}`).
pub async fn start_egress_stub_server(
    bind_addr: SocketAddr,
    stubs: Vec<OutboundCall>,
) -> Result<EgressStubHandle, ReplayError> {
    start_egress_stub_server_with_options(bind_addr, stubs, EgressStubOptions::default()).await
}

/// Starts a network-sealed outbound egress stub server with explicit [`EgressStubOptions`]
/// (e.g. canonical JSON cassette matching for LLM/API replay).
pub async fn start_egress_stub_server_with_options(
    bind_addr: SocketAddr,
    stubs: Vec<OutboundCall>,
    options: EgressStubOptions,
) -> Result<EgressStubHandle, ReplayError> {
    let ca = generate_stub_ca()?;
    let ca_cert_pem = ca.ca_cert_pem.clone();
    let listener = TcpListener::bind(bind_addr).await?;
    let local_addr = listener.local_addr()?;

    let state = Arc::new(EgressStubState {
        local_addr,
        index: Mutex::new(StubIndex::new(stubs)),
        options,
        matched_calls: AtomicUsize::new(0),
        unmatched_blocked_calls: AtomicUsize::new(0),
        ca,
        leaf_tls_cache: Mutex::new(HashMap::new()),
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
                            .serve_connection(io, svc)
                            .with_upgrades();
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
        ca_cert_pem,
        state,
        shutdown_tx: Some(shutdown_tx),
        accept_task: Some(accept_task),
    })
}

async fn handle_stub_request(
    state: Arc<EgressStubState>,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    if req.method() == Method::CONNECT {
        let authority = req
            .uri()
            .authority()
            .map(|a| a.as_str().to_string())
            .unwrap_or_else(|| "unknown.invalid:443".to_string());
        let cert_host = extract_connect_host(&authority);
        let tunnel_origin = format!("https://{authority}");
        let st = Arc::clone(&state);

        tokio::spawn(async move {
            if let Ok(upgraded) = hyper::upgrade::on(req).await {
                if let Ok(acceptor) = get_or_build_leaf_tls_acceptor(&st, &cert_host) {
                    let io = TokioIo::new(upgraded);
                    if let Ok(tls_stream) = acceptor.accept(io).await {
                        let tls_io = TokioIo::new(tls_stream);
                        let inner_state = Arc::clone(&st);
                        let origin_clone = tunnel_origin.clone();
                        let inner_svc = service_fn(move |inner_req: Request<Incoming>| {
                            let inner_st = Arc::clone(&inner_state);
                            let origin = origin_clone.clone();
                            async move {
                                handle_stub_request_inner(inner_st, inner_req, Some(origin)).await
                            }
                        });
                        let _ = hyper::server::conn::http1::Builder::new()
                            .serve_connection(tls_io, inner_svc)
                            .await;
                    }
                }
            }
        });

        let ok_resp = Response::builder()
            .status(StatusCode::OK)
            .body(Full::new(Bytes::new()))
            .unwrap_or_else(|_| sealed_599_response());
        return Ok(ok_resp);
    }

    handle_stub_request_inner(state, req, None).await
}

async fn handle_stub_request_inner(
    state: Arc<EgressStubState>,
    req: Request<Incoming>,
    tunnel_origin: Option<String>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let method = req.method().as_str().to_ascii_uppercase();
    let path_and_query = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str().to_string())
        .unwrap_or_else(|| "/".to_string());
    let (request_host, allow_host_agnostic_fallback) =
        extract_request_target_host(&req, state.local_addr, tunnel_origin.as_deref());

    let body_bytes = match Limited::new(req.into_body(), MAX_HTTP_BODY_BYTES)
        .collect()
        .await
    {
        Ok(collected) => collected.to_bytes(),
        Err(err) if err.downcast_ref::<LengthLimitError>().is_some() => {
            let mut resp = Response::new(Full::new(Bytes::from_static(
                br#"{"error":"forgeway_stub_payload_too_large"}"#,
            )));
            *resp.status_mut() = StatusCode::PAYLOAD_TOO_LARGE;
            resp.headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            return Ok(resp);
        }
        Err(_) => Bytes::new(),
    };
    let body_sha256 = sha256_hex(&body_bytes);

    let matched = {
        let mut guard = state.index.lock().unwrap_or_else(|e| e.into_inner());
        let exact = guard
            .resolve(
                request_host.as_deref(),
                allow_host_agnostic_fallback,
                &method,
                &path_and_query,
                &body_sha256,
            )
            .cloned();
        if exact.is_some() || !state.options.canonical_json_matching {
            exact
        } else if let Some(canon_sha) = canonical_json_sha256(&body_bytes) {
            guard
                .resolve(
                    request_host.as_deref(),
                    allow_host_agnostic_fallback,
                    &method,
                    &path_and_query,
                    &canon_sha,
                )
                .cloned()
        } else {
            None
        }
    };

    if let Some(stub) = matched {
        state.matched_calls.fetch_add(1, Ordering::Relaxed);
        let status = StatusCode::from_u16(stub.status).unwrap_or(StatusCode::OK);
        let mut builder = Response::builder().status(status);
        let nominated = extract_connection_nominated_from_btree(&stub.response_headers);
        let mut is_sse = false;
        let mut has_cache_control = false;
        if let Some(hdr_map) = builder.headers_mut() {
            for (k, v) in &stub.response_headers {
                let lower = k.to_ascii_lowercase();
                if is_hop_by_hop_or_framing(&lower) || nominated.contains(&lower) {
                    continue;
                }
                if lower == "content-type"
                    && v.to_ascii_lowercase().starts_with("text/event-stream")
                {
                    is_sse = true;
                }
                if lower == "cache-control" {
                    has_cache_control = true;
                }
                if let Ok(hn) = HeaderName::from_bytes(lower.as_bytes()) {
                    if lower == "set-cookie" && v.contains('\n') {
                        for part in v.split('\n') {
                            if !part.is_empty() {
                                if let Ok(hv) = HeaderValue::from_str(part) {
                                    hdr_map.append(hn.clone(), hv);
                                }
                            }
                        }
                    } else if let Ok(hv) = HeaderValue::from_str(v) {
                        hdr_map.append(hn, hv);
                    }
                }
            }
            if is_sse && !has_cache_control {
                hdr_map.insert(
                    HeaderName::from_static("cache-control"),
                    HeaderValue::from_static("no-cache"),
                );
            }
        }

        let mut resp_body = stub.raw_body_bytes();
        if is_sse && !resp_body.is_empty() && !resp_body.ends_with(b"\n\n") {
            if resp_body.ends_with(b"\n") {
                resp_body.push(b'\n');
            } else {
                resp_body.extend_from_slice(b"\n\n");
            }
        }
        let resp = builder
            .body(Full::new(Bytes::from(resp_body)))
            .unwrap_or_else(|_| sealed_599_response());
        Ok(resp)
    } else {
        state
            .unmatched_blocked_calls
            .fetch_add(1, Ordering::Relaxed);
        Ok(sealed_599_response())
    }
}

fn generate_stub_ca() -> Result<StubCaMaterial, ReplayError> {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let mut dn = DistinguishedName::new();
    dn.push(rcgen::DnType::CommonName, "Forgeway Egress Stub CA");
    params.distinguished_name = dn;
    let ca_key = KeyPair::generate()
        .map_err(|e| ReplayError::Tls(format!("generate egress stub CA key: {e}")))?;
    let ca_cert = params
        .self_signed(&ca_key)
        .map_err(|e| ReplayError::Tls(format!("self-sign egress stub CA cert: {e}")))?;
    let ca_cert_pem = ca_cert.pem();
    let ca_cert_der = ca_cert.der().to_vec();
    Ok(StubCaMaterial {
        ca_cert,
        ca_key,
        ca_cert_pem,
        ca_cert_der,
    })
}

fn get_or_build_leaf_tls_acceptor(
    state: &EgressStubState,
    host: &str,
) -> Result<TlsAcceptor, ReplayError> {
    let cache_key = host.to_ascii_lowercase();
    if let Ok(cache) = state.leaf_tls_cache.lock() {
        if let Some(acceptor) = cache.get(&cache_key) {
            return Ok(acceptor.clone());
        }
    }

    let acceptor = build_leaf_tls_acceptor(&state.ca, host)?;
    if let Ok(mut cache) = state.leaf_tls_cache.lock() {
        if cache.len() >= MAX_CACHED_LEAF_CERTS {
            cache.clear();
        }
        cache.insert(cache_key, acceptor.clone());
    }
    Ok(acceptor)
}

fn build_leaf_tls_acceptor(ca: &StubCaMaterial, host: &str) -> Result<TlsAcceptor, ReplayError> {
    let leaf_params = CertificateParams::new(vec![host.to_string()])
        .map_err(|e| ReplayError::Tls(format!("leaf cert params for `{host}`: {e}")))?;
    let leaf_key =
        KeyPair::generate().map_err(|e| ReplayError::Tls(format!("generate leaf key: {e}")))?;
    let leaf_cert = leaf_params
        .signed_by(&leaf_key, &ca.ca_cert, &ca.ca_key)
        .map_err(|e| ReplayError::Tls(format!("sign leaf cert: {e}")))?;

    let cert_chain = vec![
        CertificateDer::from(leaf_cert.der().to_vec()),
        CertificateDer::from(ca.ca_cert_der.clone()),
    ];
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut cfg = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(cert_chain, key_der)
        .map_err(|e| ReplayError::Tls(format!("rustls ServerConfig: {e}")))?;
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(cfg)))
}

fn sealed_599_response() -> Response<Full<Bytes>> {
    let status = StatusCode::from_u16(SEALED_EGRESS_STATUS).expect("599 is valid HTTP status");
    let mut resp = Response::new(Full::new(Bytes::from_static(SEALED_EGRESS_BODY.as_bytes())));
    *resp.status_mut() = status;
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    resp
}
