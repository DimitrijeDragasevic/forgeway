use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use fw_protocol::{
    sha256_hex, BehavioralDiffKind, HttpMessage, OutboundCall, RecordedExchange, ReplayCorpus,
    ReplayPolicyConfig,
};
use fw_replay::{
    prove_sqlite_migrations_under_replay, run_trifork_proof_live, start_egress_stub_server,
    ReplayError,
};
use http::header::{HeaderName, HeaderValue, CONTENT_TYPE, HOST};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use proptest::prelude::*;
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

const SEALED_EGRESS_STATUS: u16 = 599;
const SEALED_EGRESS_BODY: &str = r#"{"error":"forgeway_network_sealed_unrecorded_egress"}"#;

fn mbt_proptest_config(cases: u32) -> ProptestConfig {
    ProptestConfig {
        cases,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

// ===========================================================================
// Shared Real HTTP/1.1 Test Client Helper (over 127.0.0.1:0)
// ===========================================================================

async fn send_http1(
    addr: SocketAddr,
    method: &str,
    path_and_query: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, BTreeMap<String, String>, String) {
    let stream = TcpStream::connect(addr).await.expect("connect TCP");
    let _ = stream.set_nodelay(true);
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("HTTP/1.1 handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let mut builder = Request::builder()
        .method(Method::from_bytes(method.as_bytes()).expect("valid HTTP method"))
        .uri(path_and_query);
    {
        let hdrs = builder.headers_mut().expect("headers_mut");
        hdrs.insert(
            HOST,
            HeaderValue::from_str(&addr.to_string()).expect("valid Host header"),
        );
        hdrs.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        for (k, v) in headers {
            hdrs.insert(
                HeaderName::from_bytes(k.as_bytes()).expect("valid header name"),
                HeaderValue::from_str(v).expect("valid header value"),
            );
        }
    }

    let req = builder
        .body(Full::new(Bytes::from(body.to_string())))
        .expect("build HTTP request");
    let resp = sender.send_request(req).await.expect("send HTTP request");
    let status = resp.status().as_u16();
    let mut out_headers = BTreeMap::new();
    for (k, v) in resp.headers() {
        out_headers.insert(
            k.as_str().to_ascii_lowercase(),
            v.to_str().unwrap_or_default().to_string(),
        );
    }
    let body_bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect response body")
        .to_bytes();

    (
        status,
        out_headers,
        String::from_utf8_lossy(&body_bytes).into_owned(),
    )
}

// ===========================================================================
// 1. Live `StubServer` Egress State Machine MBT
// ===========================================================================

#[derive(Debug, Clone)]
struct StubSpec {
    target_origin: String,
    method: String,
    path_and_query: String,
    req_body: String,
    status: u16,
    resp_body: String,
}

#[derive(Debug, Clone)]
enum StubRequestAction {
    /// Send a request matching a registered stub by exact (origin, method, path, body).
    Registered { stub_idx: usize },
    /// Send a registered endpoint with a different request body (mutating methods MUST fail closed with 599;
    /// non-mutating GET falls back to the host-secondary queue).
    WithDifferentBody { stub_idx: usize, alt_body: String },
    /// Send a registered request directly to loopback without `x-forgeway-target-origin`
    /// (mutating methods MUST fail closed with 599; GET falls back to host-agnostic matching).
    WithoutOriginHeader { stub_idx: usize },
    /// Send a registered path to a completely different unrecorded target origin (MUST fail closed with 599).
    WrongOrigin { stub_idx: usize },
    /// Send an unrecorded path/method to a known origin (MUST fail closed with 599).
    UnrecordedPath {
        method: String,
        slug: String,
        body: String,
    },
}

type QueueState = (Vec<usize>, usize);
type HostPrimaryKey = (String, String, String, String);
type HostSecondaryKey = (String, String, String);
type GlobalPrimaryKey = (String, String, String);
type GlobalSecondaryKey = (String, String);

/// Independent reference oracle for `StubServer` egress matching, sequential queue consumption,
/// fail-closed HTTP 599 enforcement, and hit/block counter tracking.
struct StubServerOracle {
    specs: Vec<StubSpec>,
    /// Tracks cursor index into each exact-match queue: (normalized_host, METHOD, path, body_sha).
    host_primary_queues: HashMap<HostPrimaryKey, QueueState>,
    /// Tracks cursor index into each body-blind queue: (normalized_host, METHOD, path).
    host_secondary_queues: HashMap<HostSecondaryKey, QueueState>,
    /// Global host-agnostic primary queue: (METHOD, path, body_sha).
    global_primary_queues: HashMap<GlobalPrimaryKey, QueueState>,
    /// Global host-agnostic secondary queue: (METHOD, path).
    global_secondary_queues: HashMap<GlobalSecondaryKey, QueueState>,
    matched_calls: usize,
    unmatched_blocked_calls: usize,
}

impl StubServerOracle {
    fn new(specs: Vec<StubSpec>) -> Self {
        let mut host_primary_queues: HashMap<HostPrimaryKey, QueueState> = HashMap::new();
        let mut host_secondary_queues: HashMap<HostSecondaryKey, QueueState> = HashMap::new();
        let mut global_primary_queues: HashMap<GlobalPrimaryKey, QueueState> = HashMap::new();
        let mut global_secondary_queues: HashMap<GlobalSecondaryKey, QueueState> = HashMap::new();

        for (idx, s) in specs.iter().enumerate() {
            let host = Self::norm_host(&s.target_origin);
            let method = s.method.to_ascii_uppercase();
            let sha = sha256_hex(s.req_body.as_bytes());

            host_primary_queues
                .entry((
                    host.clone(),
                    method.clone(),
                    s.path_and_query.clone(),
                    sha.clone(),
                ))
                .or_insert_with(|| (Vec::new(), 0))
                .0
                .push(idx);
            host_secondary_queues
                .entry((host, method.clone(), s.path_and_query.clone()))
                .or_insert_with(|| (Vec::new(), 0))
                .0
                .push(idx);
            global_primary_queues
                .entry((method.clone(), s.path_and_query.clone(), sha))
                .or_insert_with(|| (Vec::new(), 0))
                .0
                .push(idx);
            global_secondary_queues
                .entry((method, s.path_and_query.clone()))
                .or_insert_with(|| (Vec::new(), 0))
                .0
                .push(idx);
        }

        Self {
            specs,
            host_primary_queues,
            host_secondary_queues,
            global_primary_queues,
            global_secondary_queues,
            matched_calls: 0,
            unmatched_blocked_calls: 0,
        }
    }

    fn norm_host(origin: &str) -> String {
        origin
            .trim()
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .trim_end_matches('/')
            .to_ascii_lowercase()
    }

    fn pop_or_repeat(entry: &mut (Vec<usize>, usize)) -> Option<usize> {
        if entry.0.is_empty() {
            return None;
        }
        let idx = entry.0[entry.1];
        if entry.1 + 1 < entry.0.len() {
            entry.1 += 1;
        }
        Some(idx)
    }

    fn sync_head(entry: &mut (Vec<usize>, usize), consumed_idx: usize) {
        if !entry.0.is_empty() && entry.0[entry.1] == consumed_idx && entry.1 + 1 < entry.0.len() {
            entry.1 += 1;
        }
    }

    fn predict(
        &mut self,
        target_origin: Option<&str>,
        method: &str,
        path_and_query: &str,
        req_body: &str,
    ) -> (u16, String) {
        let method_upper = method.to_ascii_uppercase();
        let sha = sha256_hex(req_body.as_bytes());
        let is_mutating = matches!(method_upper.as_str(), "POST" | "PUT" | "PATCH" | "DELETE");

        let matched_idx = if is_mutating {
            // Mutating methods require explicit origin + exact body SHA-256 match.
            if let Some(orig) = target_origin {
                let host = Self::norm_host(orig);
                let key = (
                    host.clone(),
                    method_upper.clone(),
                    path_and_query.to_string(),
                    sha,
                );
                if let Some(q) = self.host_primary_queues.get_mut(&key) {
                    if let Some(idx) = Self::pop_or_repeat(q) {
                        if let Some(sec) = self.host_secondary_queues.get_mut(&(
                            host,
                            method_upper.clone(),
                            path_and_query.to_string(),
                        )) {
                            Self::sync_head(sec, idx);
                        }
                        if let Some(gsec) = self
                            .global_secondary_queues
                            .get_mut(&(method_upper, path_and_query.to_string()))
                        {
                            Self::sync_head(gsec, idx);
                        }
                        Some(idx)
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            // Non-mutating (GET): try host primary -> host secondary; if no origin header (loopback),
            // fall back to global primary -> global secondary.
            let mut found = None;
            if let Some(orig) = target_origin {
                let host = Self::norm_host(orig);
                let pkey = (
                    host.clone(),
                    method_upper.clone(),
                    path_and_query.to_string(),
                    sha.clone(),
                );
                if let Some(q) = self.host_primary_queues.get_mut(&pkey) {
                    if let Some(idx) = Self::pop_or_repeat(q) {
                        if let Some(sec) = self.host_secondary_queues.get_mut(&(
                            host.clone(),
                            method_upper.clone(),
                            path_and_query.to_string(),
                        )) {
                            Self::sync_head(sec, idx);
                        }
                        if let Some(gsec) = self
                            .global_secondary_queues
                            .get_mut(&(method_upper.clone(), path_and_query.to_string()))
                        {
                            Self::sync_head(gsec, idx);
                        }
                        found = Some(idx);
                    }
                }
                if found.is_none() {
                    let skey = (host, method_upper.clone(), path_and_query.to_string());
                    if let Some(sec) = self.host_secondary_queues.get_mut(&skey) {
                        if let Some(idx) = Self::pop_or_repeat(sec) {
                            if let Some(gsec) = self
                                .global_secondary_queues
                                .get_mut(&(method_upper.clone(), path_and_query.to_string()))
                            {
                                Self::sync_head(gsec, idx);
                            }
                            found = Some(idx);
                        }
                    }
                }
            } else {
                let gpkey = (method_upper.clone(), path_and_query.to_string(), sha);
                if let Some(q) = self.global_primary_queues.get_mut(&gpkey) {
                    if let Some(idx) = Self::pop_or_repeat(q) {
                        if let Some(gsec) = self
                            .global_secondary_queues
                            .get_mut(&(method_upper.clone(), path_and_query.to_string()))
                        {
                            Self::sync_head(gsec, idx);
                        }
                        found = Some(idx);
                    }
                }
                if found.is_none() {
                    let gskey = (method_upper, path_and_query.to_string());
                    if let Some(gsec) = self.global_secondary_queues.get_mut(&gskey) {
                        found = Self::pop_or_repeat(gsec);
                    }
                }
            }
            found
        };

        if let Some(idx) = matched_idx {
            self.matched_calls += 1;
            let spec = &self.specs[idx];
            (spec.status, spec.resp_body.clone())
        } else {
            self.unmatched_blocked_calls += 1;
            (SEALED_EGRESS_STATUS, SEALED_EGRESS_BODY.to_string())
        }
    }
}

fn arb_stub_spec() -> impl Strategy<Value = StubSpec> {
    (
        prop_oneof![
            Just("https://api.payments.test".to_string()),
            Just("https://api.inventory.test".to_string()),
        ],
        prop_oneof![
            Just("GET".to_string()),
            Just("POST".to_string()),
            Just("PUT".to_string()),
            Just("PATCH".to_string()),
            Just("DELETE".to_string()),
        ],
        prop_oneof![
            Just("/v1/charge".to_string()),
            Just("/v1/items?limit=10".to_string()),
            Just("/v1/orders/42".to_string()),
            Just("/v1/ledger".to_string()),
        ],
        prop_oneof![
            Just(200u16),
            Just(201u16),
            Just(202u16),
            Just(400u16),
            Just(404u16),
            Just(409u16),
            Just(500u16),
            Just(503u16),
        ],
        "[a-z0-9]{4,10}",
        0u32..=10_000u32,
    )
        .prop_map(
            |(target_origin, method, path_and_query, status, tag, seq)| {
                let req_body = if method == "GET" {
                    String::new()
                } else {
                    json!({"tag": tag, "seq": seq}).to_string()
                };
                let resp_body = json!({
                    "ok": status < 400,
                    "status": status,
                    "tag": tag,
                    "seq": seq
                })
                .to_string();
                StubSpec {
                    target_origin,
                    method,
                    path_and_query,
                    req_body,
                    status,
                    resp_body,
                }
            },
        )
}

fn arb_stub_request_action() -> impl Strategy<Value = StubRequestAction> {
    prop_oneof![
        4 => any::<usize>().prop_map(|stub_idx| StubRequestAction::Registered { stub_idx }),
        2 => (any::<usize>(), "[a-z0-9]{6,12}").prop_map(|(stub_idx, alt)| {
            StubRequestAction::WithDifferentBody {
                stub_idx,
                alt_body: json!({"mutated_payload": alt}).to_string(),
            }
        }),
        2 => any::<usize>().prop_map(|stub_idx| StubRequestAction::WithoutOriginHeader { stub_idx }),
        2 => any::<usize>().prop_map(|stub_idx| StubRequestAction::WrongOrigin { stub_idx }),
        2 => (
            prop_oneof![Just("GET".to_string()), Just("POST".to_string()), Just("DELETE".to_string())],
            "[a-z]{4,8}",
            "[a-z0-9]{3,8}",
        )
            .prop_map(|(method, slug, payload)| StubRequestAction::UnrecordedPath {
                method,
                slug,
                body: json!({"unrecorded": payload}).to_string(),
            }),
    ]
}

#[test]
fn mbt_live_stub_server_egress_state_machine() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let mut runner = proptest::test_runner::TestRunner::new(mbt_proptest_config(20));
    let strat = (
        proptest::collection::vec(arb_stub_spec(), 2..=6),
        any::<bool>(),
        proptest::collection::vec(arb_stub_request_action(), 8..=18),
    );

    runner
        .run(&strat, |(mut specs, add_sequential_followup, actions)| {
            // Optionally register a second sequential response for specs[0] (same origin, method,
            // path, and request body) to exercise sequential queue advancement and repeat-last
            // semantics on both GET and mutating methods.
            if add_sequential_followup {
                let mut second = specs[0].clone();
                second.status = if second.status == 200 { 202 } else { 200 };
                second.resp_body = json!({
                    "ok": true,
                    "sequential_step": 2,
                    "path": second.path_and_query,
                })
                .to_string();
                specs.push(second);
            }

            rt.block_on(async {
                // Convert generated specs into OutboundCall stubs.
                let stubs: Vec<OutboundCall> = specs
                    .iter()
                    .map(|s| {
                        let mut headers = BTreeMap::new();
                        headers.insert("content-type".to_string(), "application/json".to_string());
                        OutboundCall {
                            target_origin: s.target_origin.clone(),
                            method: s.method.clone(),
                            path_and_query: s.path_and_query.clone(),
                            request_body_sha256: sha256_hex(s.req_body.as_bytes()),
                            status: s.status,
                            response_headers: headers,
                            response_body_utf8: s.resp_body.clone(),
                        }
                    })
                    .collect();

                let server =
                    start_egress_stub_server("127.0.0.1:0".parse().expect("bind addr"), stubs)
                        .await
                        .expect("start egress stub server");
                let addr = server.local_addr();
                let mut oracle = StubServerOracle::new(specs.clone());

                for (step_idx, action) in actions.iter().enumerate() {
                    let (target_origin, method, path, req_body) = match action {
                        StubRequestAction::Registered { stub_idx } => {
                            let s = &specs[stub_idx % specs.len()];
                            (
                                Some(s.target_origin.as_str()),
                                s.method.clone(),
                                s.path_and_query.clone(),
                                s.req_body.clone(),
                            )
                        }
                        StubRequestAction::WithDifferentBody { stub_idx, alt_body } => {
                            let s = &specs[stub_idx % specs.len()];
                            (
                                Some(s.target_origin.as_str()),
                                s.method.clone(),
                                s.path_and_query.clone(),
                                alt_body.clone(),
                            )
                        }
                        StubRequestAction::WithoutOriginHeader { stub_idx } => {
                            let s = &specs[stub_idx % specs.len()];
                            (
                                None,
                                s.method.clone(),
                                s.path_and_query.clone(),
                                s.req_body.clone(),
                            )
                        }
                        StubRequestAction::WrongOrigin { stub_idx } => {
                            let s = &specs[stub_idx % specs.len()];
                            (
                                Some("https://unregistered-egress.invalid"),
                                s.method.clone(),
                                s.path_and_query.clone(),
                                s.req_body.clone(),
                            )
                        }
                        StubRequestAction::UnrecordedPath { method, slug, body } => (
                            Some("https://api.payments.test"),
                            method.clone(),
                            format!("/unrecorded/{slug}"),
                            if method == "GET" {
                                String::new()
                            } else {
                                body.clone()
                            },
                        ),
                    };

                    let (expected_status, expected_body) =
                        oracle.predict(target_origin, &method, &path, &req_body);

                    let extra_headers: Vec<(&str, &str)> = match target_origin {
                        Some(orig) => vec![("x-forgeway-target-origin", orig)],
                        None => vec![],
                    };
                    let (actual_status, _, actual_body) =
                        send_http1(addr, &method, &path, &extra_headers, &req_body).await;

                    assert_eq!(
                        actual_status, expected_status,
                        "step {step_idx} ({action:?}): status mismatch for {method} {path} (origin={target_origin:?})"
                    );
                    assert_eq!(
                        actual_body, expected_body,
                        "step {step_idx} ({action:?}): body mismatch for {method} {path} (origin={target_origin:?})"
                    );
                    assert_eq!(
                        server.matched_calls(),
                        oracle.matched_calls,
                        "step {step_idx}: matched_calls counter diverged from oracle"
                    );
                    assert_eq!(
                        server.unmatched_blocked_calls(),
                        oracle.unmatched_blocked_calls,
                        "step {step_idx}: unmatched_blocked_calls counter diverged from oracle"
                    );
                }

                server.shutdown();
            });
            Ok(())
        })
        .expect("StubServer egress state machine MBT passed");
}

// ===========================================================================
// 2. Multi-Exchange `TriFork` Corpus Differential Oracle MBT (Live HTTP)
// ===========================================================================

#[derive(Debug, Clone)]
struct ExchangeScenario {
    method: String,
    path: String,
    stable_id: i64,
    stable_name: String,
    stable_active: bool,
    base_status: u16,
    /// Dynamic noise fields differing across Base-A, Base-B, Candidate.
    has_timestamp_noise: bool,
    has_uuid_noise: bool,
    has_nested_trace_noise: bool,
    has_varlen_array_noise: bool,
    /// Controlled candidate mutations.
    cand_status_override: Option<u16>,
    mutate_stable_value: bool,
    remove_stable_field: bool,
    break_timestamp_noise_type: bool,
    break_varlen_array_elem_type: bool,
    break_content_type_header: bool,
    add_non_breaking_field: bool,
    /// SQL query counts reported via `x-fw-sql-queries`.
    base_a_sql: u64,
    base_b_sql: u64,
    cand_sql: u64,
}

#[derive(Debug, Clone)]
struct MockTargetResponse {
    status: u16,
    content_type: String,
    body: String,
    sql_queries: u64,
}

struct EphemeralTriForkServer {
    addr: SocketAddr,
    shutdown_tx: Option<watch::Sender<bool>>,
    task: Option<JoinHandle<()>>,
}

impl EphemeralTriForkServer {
    fn origin(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl Drop for EphemeralTriForkServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

async fn spawn_trifork_target_server(
    routes: HashMap<(String, String), MockTargetResponse>,
) -> EphemeralTriForkServer {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind trifork target");
    let addr = listener.local_addr().expect("local_addr");
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let shared_routes = Arc::new(routes);

    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { continue };
                    let _ = stream.set_nodelay(true);
                    let routes = Arc::clone(&shared_routes);
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let routes = Arc::clone(&routes);
                            async move {
                                let method = req.method().as_str().to_ascii_uppercase();
                                let pq = req
                                    .uri()
                                    .path_and_query()
                                    .map(|v| v.as_str().to_string())
                                    .unwrap_or_else(|| "/".to_string());
                                let _ = req.into_body().collect().await;

                                let resp_spec = routes
                                    .get(&(method, pq))
                                    .cloned()
                                    .unwrap_or_else(|| MockTargetResponse {
                                        status: 404,
                                        content_type: "application/json".to_string(),
                                        body: r#"{"error":"route_not_found"}"#.to_string(),
                                        sql_queries: 0,
                                    });

                                let resp = Response::builder()
                                    .status(
                                        StatusCode::from_u16(resp_spec.status)
                                            .unwrap_or(StatusCode::OK),
                                    )
                                    .header(CONTENT_TYPE, resp_spec.content_type)
                                    .header("x-fw-sql-queries", resp_spec.sql_queries.to_string())
                                    .body(Full::new(Bytes::from(resp_spec.body)))
                                    .expect("build response");
                                Ok::<_, Infallible>(resp)
                            }
                        });
                        let _ = hyper::server::conn::http1::Builder::new()
                            .serve_connection(io, svc)
                            .await;
                    });
                }
            }
        }
    });

    EphemeralTriForkServer {
        addr,
        shutdown_tx: Some(shutdown_tx),
        task: Some(task),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct TriForkOracleVerdict {
    total_exchanges: usize,
    identical_count: usize,
    auto_masked_noise_paths: BTreeSet<String>,
    /// Expected (exchange_id, diff_kind_debug, json_path, is_breaking) set.
    expected_deltas: BTreeSet<(String, String, String, bool)>,
    breaking_deltas: usize,
    base_5xx_count: usize,
    candidate_5xx_count: usize,
    base_sql_queries: u64,
    candidate_sql_queries: u64,
    passed: bool,
}

/// Independent reference oracle for multi-exchange TriFork classification.
struct TriForkOracle;

impl TriForkOracle {
    fn evaluate(
        scenarios: &[ExchangeScenario],
        policy: &ReplayPolicyConfig,
    ) -> TriForkOracleVerdict {
        let total_exchanges = scenarios.len();
        let mut identical_count = 0usize;
        let mut auto_masked_noise_paths = BTreeSet::new();
        let mut expected_deltas = BTreeSet::new();
        let mut base_5xx_count = 0usize;
        let mut candidate_5xx_count = 0usize;
        let mut base_sql_queries = 0u64;
        let mut candidate_sql_queries = 0u64;

        for (idx, sc) in scenarios.iter().enumerate() {
            let ex_id = format!("ex-{:06}", idx + 1);
            let cand_status = sc.cand_status_override.unwrap_or(sc.base_status);
            if (500..=599).contains(&sc.base_status) {
                base_5xx_count += 1;
            }
            if (500..=599).contains(&cand_status) {
                candidate_5xx_count += 1;
            }

            let calibrated_base_sql = sc.base_a_sql.max(sc.base_b_sql);
            base_sql_queries = base_sql_queries.saturating_add(calibrated_base_sql);
            candidate_sql_queries = candidate_sql_queries.saturating_add(sc.cand_sql);

            if sc.has_timestamp_noise {
                auto_masked_noise_paths.insert("$.timestamp".to_string());
            }
            if sc.has_uuid_noise {
                auto_masked_noise_paths.insert("$.request_uuid".to_string());
            }
            if sc.has_nested_trace_noise {
                auto_masked_noise_paths.insert("$.meta.trace_id".to_string());
            }
            if sc.has_varlen_array_noise {
                auto_masked_noise_paths.insert("$.var_items".to_string());
            }

            let deltas_before = expected_deltas.len();

            if cand_status != sc.base_status {
                expected_deltas.insert((
                    ex_id.clone(),
                    format!("{:?}", BehavioralDiffKind::StatusChanged),
                    "$".to_string(),
                    true,
                ));
            }
            let ignore_content_type = policy
                .ignore_headers
                .iter()
                .any(|h| h.trim().eq_ignore_ascii_case("content-type"));
            if sc.break_content_type_header && !ignore_content_type {
                expected_deltas.insert((
                    ex_id.clone(),
                    format!("{:?}", BehavioralDiffKind::BodyTextChanged),
                    "$header.content-type".to_string(),
                    true,
                ));
            }
            if sc.mutate_stable_value {
                expected_deltas.insert((
                    ex_id.clone(),
                    format!("{:?}", BehavioralDiffKind::JsonValueChanged),
                    "$.id".to_string(),
                    true,
                ));
            }
            if sc.remove_stable_field {
                expected_deltas.insert((
                    ex_id.clone(),
                    format!("{:?}", BehavioralDiffKind::JsonFieldRemoved),
                    "$.active".to_string(),
                    policy.fail_on_schema_break,
                ));
            }
            if sc.has_timestamp_noise && sc.break_timestamp_noise_type {
                // Noise-masked field with agreed Base-A/Base-B type (string) turned into number in Candidate.
                expected_deltas.insert((
                    ex_id.clone(),
                    format!("{:?}", BehavioralDiffKind::JsonTypeChanged),
                    "$.timestamp".to_string(),
                    true,
                ));
            }
            if sc.has_varlen_array_noise && sc.break_varlen_array_elem_type {
                // Variable-length array of numbers in Base-A/Base-B has a string at index 1 in Candidate.
                expected_deltas.insert((
                    ex_id.clone(),
                    format!("{:?}", BehavioralDiffKind::JsonTypeChanged),
                    "$.var_items[1]".to_string(),
                    true,
                ));
            }
            if sc.add_non_breaking_field {
                expected_deltas.insert((
                    ex_id.clone(),
                    format!("{:?}", BehavioralDiffKind::JsonFieldAdded),
                    "$.extra_v2".to_string(),
                    false,
                ));
            }

            let added_sql = (sc.cand_sql as i64).saturating_sub(calibrated_base_sql as i64);
            if added_sql > policy.max_added_queries_per_req {
                expected_deltas.insert((
                    ex_id.clone(),
                    format!("{:?}", BehavioralDiffKind::SqlQueryRegression),
                    "$".to_string(),
                    true,
                ));
            }

            if expected_deltas.len() == deltas_before {
                identical_count += 1;
            }
        }

        let breaking_deltas = expected_deltas
            .iter()
            .filter(|(_, _, _, is_breaking)| *is_breaking)
            .count();
        let status_5xx_ok = !policy.fail_on_5xx_increase || candidate_5xx_count <= base_5xx_count;
        let passed = breaking_deltas == 0 && status_5xx_ok;

        TriForkOracleVerdict {
            total_exchanges,
            identical_count,
            auto_masked_noise_paths,
            expected_deltas,
            breaking_deltas,
            base_5xx_count,
            candidate_5xx_count,
            base_sql_queries,
            candidate_sql_queries,
            passed,
        }
    }
}

fn build_exchange_body(sc: &ExchangeScenario, variant: &str, idx: usize) -> String {
    let mut obj = Map::new();
    let id_val = if variant == "cand" && sc.mutate_stable_value {
        sc.stable_id + 10_000
    } else {
        sc.stable_id
    };
    obj.insert("id".to_string(), json!(id_val));
    obj.insert("name".to_string(), json!(sc.stable_name));

    if !(variant == "cand" && sc.remove_stable_field) {
        obj.insert("active".to_string(), json!(sc.stable_active));
    }

    if sc.has_timestamp_noise {
        let ts_val = match variant {
            "base_a" => json!(format!("2026-12-14T10:00:{:02}Z", idx % 50)),
            "base_b" => json!(format!("2026-12-14T10:01:{:02}Z", idx % 50)),
            _ if sc.break_timestamp_noise_type => json!(1_797_242_400i64 + idx as i64),
            _ => json!(format!("2026-12-14T10:02:{:02}Z", idx % 50)),
        };
        obj.insert("timestamp".to_string(), ts_val);
    }

    if sc.has_uuid_noise {
        let uuid_val = match variant {
            "base_a" => format!("00000000-0000-4000-8000-aaaaaa{:06}", idx),
            "base_b" => format!("00000000-0000-4000-8000-bbbbbb{:06}", idx),
            _ => format!("00000000-0000-4000-8000-cccccc{:06}", idx),
        };
        obj.insert("request_uuid".to_string(), json!(uuid_val));
    }

    let mut meta = Map::new();
    meta.insert("region".to_string(), json!("us-east-1"));
    if sc.has_nested_trace_noise {
        let trace_val = match variant {
            "base_a" => format!("trace-a-{idx}"),
            "base_b" => format!("trace-b-{idx}"),
            _ => format!("trace-c-{idx}"),
        };
        meta.insert("trace_id".to_string(), json!(trace_val));
    }
    obj.insert("meta".to_string(), Value::Object(meta));

    if sc.has_varlen_array_noise {
        let arr_val = match variant {
            "base_a" => json!([1, 2]),
            "base_b" => json!([1, 2, 3]),
            _ if sc.break_varlen_array_elem_type => json!([1, "wrong_elem_type", 3]),
            _ => json!([1, 2, 3, 4]),
        };
        obj.insert("var_items".to_string(), arr_val);
    }

    if variant == "cand" && sc.add_non_breaking_field {
        obj.insert("extra_v2".to_string(), json!("additive_ok"));
    }

    Value::Object(obj).to_string()
}

fn arb_exchange_scenarios() -> impl Strategy<Value = Vec<ExchangeScenario>> {
    let single = (
        prop_oneof![Just("GET".to_string()), Just("POST".to_string())],
        1i64..=500i64,
        "[a-z]{3,8}",
        any::<bool>(),
        prop_oneof![Just(200u16), Just(201u16)],
        (any::<bool>(), any::<bool>(), any::<bool>(), any::<bool>()),
        (
            prop_oneof![
                6 => Just(None),
                1 => Just(Some(404u16)),
                1 => Just(Some(500u16)),
                1 => Just(Some(503u16)),
            ],
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
        ),
        (1u64..=5u64, 1u64..=6u64, 1u64..=14u64),
    )
        .prop_map(
            |(
                method,
                stable_id,
                stable_name,
                stable_active,
                base_status,
                (
                    has_timestamp_noise,
                    has_uuid_noise,
                    has_nested_trace_noise,
                    has_varlen_array_noise,
                ),
                (
                    cand_status_override,
                    mutate_stable_value,
                    remove_stable_field,
                    break_timestamp_noise_type,
                    break_varlen_array_elem_type,
                    break_content_type_header,
                    add_non_breaking_field,
                ),
                (base_a_sql, base_b_sql, cand_sql),
            )| ExchangeScenario {
                method,
                path: String::new(), // assigned unique path per index below
                stable_id,
                stable_name,
                stable_active,
                base_status,
                has_timestamp_noise,
                has_uuid_noise,
                has_nested_trace_noise,
                has_varlen_array_noise,
                cand_status_override,
                mutate_stable_value,
                remove_stable_field,
                break_timestamp_noise_type,
                break_varlen_array_elem_type,
                break_content_type_header,
                add_non_breaking_field,
                base_a_sql,
                base_b_sql,
                cand_sql,
            },
        );

    proptest::collection::vec(single, 3..=7).prop_map(|mut list| {
        for (idx, sc) in list.iter_mut().enumerate() {
            sc.path = format!("/v1/resources/{idx}?kind={}", sc.stable_name);
        }
        list
    })
}

#[test]
fn mbt_trifork_multi_exchange_differential_oracle() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let mut runner = proptest::test_runner::TestRunner::new(mbt_proptest_config(20));
    let strat = (
        arb_exchange_scenarios(),
        0i64..=3i64,
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
    );

    runner
        .run(
            &strat,
            |(
                scenarios,
                max_added_queries_per_req,
                fail_on_5xx_increase,
                fail_on_schema_break,
                ignore_content_type,
            )| {
                rt.block_on(async {
                    let mut ignore_headers = vec!["date".to_string(), "x-request-id".to_string()];
                    if ignore_content_type {
                        ignore_headers.push("Content-Type".to_string());
                    }
                    let policy = ReplayPolicyConfig {
                        max_added_queries_per_req,
                        fail_on_5xx_increase,
                        fail_on_schema_break,
                        ignore_headers,
                        canonical_json_matching: false,
                    };

                    let mut base_a_routes = HashMap::new();
                    let mut base_b_routes = HashMap::new();
                    let mut cand_routes = HashMap::new();
                    let mut exchanges = Vec::with_capacity(scenarios.len());

                    for (idx, sc) in scenarios.iter().enumerate() {
                        let key = (sc.method.clone(), sc.path.clone());
                        base_a_routes.insert(
                            key.clone(),
                            MockTargetResponse {
                                status: sc.base_status,
                                content_type: "application/json".to_string(),
                                body: build_exchange_body(sc, "base_a", idx),
                                sql_queries: sc.base_a_sql,
                            },
                        );
                        base_b_routes.insert(
                            key.clone(),
                            MockTargetResponse {
                                status: sc.base_status,
                                content_type: "application/json".to_string(),
                                body: build_exchange_body(sc, "base_b", idx),
                                sql_queries: sc.base_b_sql,
                            },
                        );
                        cand_routes.insert(
                            key,
                            MockTargetResponse {
                                status: sc.cand_status_override.unwrap_or(sc.base_status),
                                content_type: if sc.break_content_type_header {
                                    "text/plain".to_string()
                                } else {
                                    "application/json".to_string()
                                },
                                body: build_exchange_body(sc, "cand", idx),
                                sql_queries: sc.cand_sql,
                            },
                        );

                        exchanges.push(RecordedExchange {
                            exchange_id: format!("ex-{:06}", idx + 1),
                            recorded_at_utc: "2026-12-14T10:00:00Z".to_string(),
                            inbound_request: HttpMessage {
                                method: Some(sc.method.clone()),
                                path: Some(sc.path.clone()),
                                status: None,
                                headers: BTreeMap::new(),
                                body_utf8: if sc.method == "POST" {
                                    r#"{"op":"check"}"#.to_string()
                                } else {
                                    String::new()
                                },
                            },
                            recorded_response: HttpMessage {
                                method: None,
                                path: None,
                                status: Some(sc.base_status),
                                headers: BTreeMap::new(),
                                body_utf8: "{}".to_string(),
                            },
                            outbound_calls: Vec::new(),
                            sql_query_count: Some(sc.base_a_sql),
                        });
                    }

                    let corpus = ReplayCorpus {
                        corpus_id: "mbt-trifork-corpus".to_string(),
                        created_at_utc: "2026-12-14T10:00:00Z".to_string(),
                        pii_scrubbed: true,
                        exchanges,
                    };

                    let srv_a = spawn_trifork_target_server(base_a_routes).await;
                    let srv_b = spawn_trifork_target_server(base_b_routes).await;
                    let srv_cand = spawn_trifork_target_server(cand_routes).await;

                    let report = run_trifork_proof_live(
                        &corpus,
                        &srv_a.origin(),
                        &srv_b.origin(),
                        &srv_cand.origin(),
                        &policy,
                        None,
                    )
                    .await
                    .expect("run_trifork_proof_live succeeded");

                    srv_a.shutdown();
                    srv_b.shutdown();
                    srv_cand.shutdown();

                    let oracle = TriForkOracle::evaluate(&scenarios, &policy);

                    assert_eq!(report.total_exchanges, oracle.total_exchanges);
                    assert_eq!(report.identical_count, oracle.identical_count);
                    assert_eq!(report.base_5xx_count, oracle.base_5xx_count);
                    assert_eq!(report.candidate_5xx_count, oracle.candidate_5xx_count);
                    assert_eq!(report.base_sql_queries, oracle.base_sql_queries);
                    assert_eq!(report.candidate_sql_queries, oracle.candidate_sql_queries);
                    assert_eq!(report.breaking_deltas, oracle.breaking_deltas);
                    assert_eq!(report.passed, oracle.passed);

                    let actual_noise: BTreeSet<String> =
                        report.auto_masked_noise_paths.iter().cloned().collect();
                    assert_eq!(
                        actual_noise, oracle.auto_masked_noise_paths,
                        "auto_masked_noise_paths diverged from TriForkOracle"
                    );

                    let actual_deltas: BTreeSet<(String, String, String, bool)> = report
                        .deltas
                        .iter()
                        .map(|d| {
                            (
                                d.exchange_id.clone(),
                                format!("{:?}", d.kind),
                                d.json_path.clone(),
                                d.is_breaking,
                            )
                        })
                        .collect();
                    assert_eq!(
                        actual_deltas, oracle.expected_deltas,
                        "deltas diverged from TriForkOracle"
                    );
                });
                Ok(())
            },
        )
        .expect("TriFork multi-exchange differential oracle MBT passed");
}

// ===========================================================================
// 3. Live SQLite `MigrationProver` State Machine MBT
// ===========================================================================

#[derive(Debug, Clone)]
enum MigrationStep {
    /// Safe: add a new nullable column to `accounts`.
    AddNullableColumn,
    /// Safe: create an auxiliary table.
    CreateAuxTable,
    /// Safe: create a new index using PostgreSQL `CONCURRENTLY` syntax (normalized by prover).
    CreateConcurrentIndex,
    /// Safe no-op: `ALTER TABLE IF EXISTS` on a non-existent table (normalized to 0 statements).
    AlterGhostTableIfExists,
    /// Safe DML: insert a valid account + valid referencing order.
    InsertValidAccountAndOrder,
    /// Unsafe (plan regression): drop `idx_accounts_email` so the indexed workload query degrades to SCAN.
    DropAccountsEmailIndex,
    /// Safe recovery: recreate `idx_accounts_email`.
    RecreateAccountsEmailIndex,
    /// Unsafe (FK violation): insert an order referencing a non-existent account_id.
    InsertOrphanOrder,
    /// Broken DDL: syntax error -> must fail with `ReplayError::Sqlite` and roll back cleanly.
    BrokenSyntaxDdl,
    /// Broken DDL: add duplicate column `email` to `accounts` -> must fail with `ReplayError::Sqlite`.
    DuplicateColumnDdl,
    /// Broken DDL: alter a missing table without `IF EXISTS` -> must fail with `ReplayError::Sqlite`.
    AlterMissingTableDdl,
}

#[derive(Debug, PartialEq, Eq)]
enum ExpectedMigrationRound {
    SqlError,
    Proof {
        expect_plan_regression: bool,
        expect_fk_violation: bool,
        expected_statements: usize,
        expected_passed_ignoring_host_jitter: bool,
    },
}

/// Independent stateful oracle tracking SQLite schema, indexes, FK integrity,
/// and expected `MigrationProver` verdicts across sequential migration rounds.
struct MigrationProverOracle {
    email_index_present: bool,
    fk_violated: bool,
    next_id: i64,
    step_counter: usize,
}

impl MigrationProverOracle {
    fn new(seed_rows: i64) -> Self {
        Self {
            email_index_present: true,
            fk_violated: false,
            next_id: seed_rows + 100,
            step_counter: 0,
        }
    }

    fn apply_step(&mut self, step: &MigrationStep) -> (String, ExpectedMigrationRound) {
        self.step_counter += 1;
        let k = self.step_counter;

        match step {
            MigrationStep::AddNullableColumn => {
                let sql = format!("ALTER TABLE accounts ADD COLUMN note_{k} TEXT DEFAULT '';");
                let verdict = ExpectedMigrationRound::Proof {
                    expect_plan_regression: false,
                    expect_fk_violation: self.fk_violated,
                    expected_statements: 1,
                    expected_passed_ignoring_host_jitter: !self.fk_violated,
                };
                (sql, verdict)
            }
            MigrationStep::CreateAuxTable => {
                let sql = format!(
                    "CREATE TABLE audit_log_{k} (id INTEGER PRIMARY KEY, detail TEXT NOT NULL);"
                );
                let verdict = ExpectedMigrationRound::Proof {
                    expect_plan_regression: false,
                    expect_fk_violation: self.fk_violated,
                    expected_statements: 1,
                    expected_passed_ignoring_host_jitter: !self.fk_violated,
                };
                (sql, verdict)
            }
            MigrationStep::CreateConcurrentIndex => {
                let sql = format!(
                    "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_orders_status_{k} ON orders(status);"
                );
                let verdict = ExpectedMigrationRound::Proof {
                    expect_plan_regression: false,
                    expect_fk_violation: self.fk_violated,
                    expected_statements: 1,
                    expected_passed_ignoring_host_jitter: !self.fk_violated,
                };
                (sql, verdict)
            }
            MigrationStep::AlterGhostTableIfExists => {
                let sql = format!("ALTER TABLE IF EXISTS ghost_table_{k} ADD COLUMN extra TEXT;");
                let verdict = ExpectedMigrationRound::Proof {
                    expect_plan_regression: false,
                    expect_fk_violation: self.fk_violated,
                    expected_statements: 0,
                    expected_passed_ignoring_host_jitter: !self.fk_violated,
                };
                (sql, verdict)
            }
            MigrationStep::InsertValidAccountAndOrder => {
                let acc_id = self.next_id;
                let ord_id = self.next_id + 1;
                self.next_id += 2;
                let sql = format!(
                    "INSERT INTO accounts (id, email, region, balance) VALUES ({acc_id}, 'valid{acc_id}@example.com', 'us-east', 500);\n\
                     INSERT INTO orders (id, account_id, status, total_cents) VALUES ({ord_id}, {acc_id}, 'paid', 2500);"
                );
                let verdict = ExpectedMigrationRound::Proof {
                    expect_plan_regression: false,
                    expect_fk_violation: self.fk_violated,
                    expected_statements: 2,
                    expected_passed_ignoring_host_jitter: !self.fk_violated,
                };
                (sql, verdict)
            }
            MigrationStep::DropAccountsEmailIndex => {
                let sql = "DROP INDEX IF EXISTS idx_accounts_email;".to_string();
                let regressed = self.email_index_present;
                self.email_index_present = false;
                let verdict = ExpectedMigrationRound::Proof {
                    expect_plan_regression: regressed,
                    expect_fk_violation: self.fk_violated,
                    expected_statements: 1,
                    expected_passed_ignoring_host_jitter: !regressed && !self.fk_violated,
                };
                (sql, verdict)
            }
            MigrationStep::RecreateAccountsEmailIndex => {
                let sql =
                    "CREATE INDEX IF NOT EXISTS idx_accounts_email ON accounts(email);".to_string();
                self.email_index_present = true;
                let verdict = ExpectedMigrationRound::Proof {
                    expect_plan_regression: false,
                    expect_fk_violation: self.fk_violated,
                    expected_statements: 1,
                    expected_passed_ignoring_host_jitter: !self.fk_violated,
                };
                (sql, verdict)
            }
            MigrationStep::InsertOrphanOrder => {
                let ord_id = self.next_id;
                self.next_id += 1;
                let sql = format!(
                    "INSERT INTO orders (id, account_id, status, total_cents) VALUES ({ord_id}, 9999999, 'orphan', 100);"
                );
                self.fk_violated = true;
                let verdict = ExpectedMigrationRound::Proof {
                    expect_plan_regression: false,
                    expect_fk_violation: true,
                    expected_statements: 1,
                    expected_passed_ignoring_host_jitter: false,
                };
                (sql, verdict)
            }
            MigrationStep::BrokenSyntaxDdl => {
                let sql = "ALTER TABLE accounts ADD INVALID SYNTAX ???;".to_string();
                (sql, ExpectedMigrationRound::SqlError)
            }
            MigrationStep::DuplicateColumnDdl => {
                let sql = "ALTER TABLE accounts ADD COLUMN email TEXT;".to_string();
                (sql, ExpectedMigrationRound::SqlError)
            }
            MigrationStep::AlterMissingTableDdl => {
                let sql = format!("ALTER TABLE missing_tbl_{k} ADD COLUMN nope TEXT;");
                (sql, ExpectedMigrationRound::SqlError)
            }
        }
    }
}

fn setup_seeded_sqlite_db(db_path: &std::path::Path, seed_rows: i64) {
    let conn = Connection::open(db_path).expect("open sqlite db");
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;
         CREATE TABLE accounts (
             id INTEGER PRIMARY KEY,
             email TEXT NOT NULL,
             region TEXT NOT NULL,
             balance INTEGER NOT NULL
         );
         CREATE INDEX idx_accounts_email ON accounts(email);
         CREATE INDEX idx_accounts_region ON accounts(region);
         CREATE TABLE orders (
             id INTEGER PRIMARY KEY,
             account_id INTEGER NOT NULL REFERENCES accounts(id),
             status TEXT NOT NULL,
             total_cents INTEGER NOT NULL
         );
         CREATE INDEX idx_orders_account_id ON orders(account_id);",
    )
    .expect("create initial schema");

    let tx = conn.unchecked_transaction().expect("begin seed tx");
    for i in 1..=seed_rows {
        let region = if i % 2 == 0 { "us-east" } else { "eu-west" };
        tx.execute(
            "INSERT INTO accounts (id, email, region, balance) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![i, format!("user{i}@example.com"), region, i * 100],
        )
        .expect("insert account");
        tx.execute(
            "INSERT INTO orders (id, account_id, status, total_cents) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![i, i, "paid", i * 50],
        )
        .expect("insert order");
    }
    tx.commit().expect("commit seed tx");
}

fn arb_migration_steps() -> impl Strategy<Value = Vec<MigrationStep>> {
    let step = prop_oneof![
        3 => Just(MigrationStep::AddNullableColumn),
        2 => Just(MigrationStep::CreateAuxTable),
        2 => Just(MigrationStep::CreateConcurrentIndex),
        2 => Just(MigrationStep::AlterGhostTableIfExists),
        2 => Just(MigrationStep::InsertValidAccountAndOrder),
        2 => Just(MigrationStep::DropAccountsEmailIndex),
        2 => Just(MigrationStep::RecreateAccountsEmailIndex),
        1 => Just(MigrationStep::InsertOrphanOrder),
        1 => Just(MigrationStep::BrokenSyntaxDdl),
        1 => Just(MigrationStep::DuplicateColumnDdl),
        1 => Just(MigrationStep::AlterMissingTableDdl),
    ];
    proptest::collection::vec(step, 3..=7)
}

#[test]
fn mbt_live_sqlite_migration_prover_state_machine() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let mut runner = proptest::test_runner::TestRunner::new(mbt_proptest_config(16));
    let strat = (30i64..=60i64, arb_migration_steps(), any::<bool>());

    runner
        .run(&strat, |(seed_rows, steps, end_with_drop_workload_table)| {
            rt.block_on(async {
                let tmp = TempDir::new().expect("create tempdir");
                let db_path = tmp.path().join("mbt_sqlite.db");
                setup_seeded_sqlite_db(&db_path, seed_rows);

                let workload_queries = vec![
                    "SELECT id, balance FROM accounts WHERE email = 'user1@example.com'"
                        .to_string(),
                    "SELECT id, total_cents FROM orders WHERE account_id = 1".to_string(),
                ];

                let mut oracle = MigrationProverOracle::new(seed_rows);

                for (round_idx, step) in steps.iter().enumerate() {
                    let (sql, expected) = oracle.apply_step(step);
                    let migration_files = vec![(format!("00{}_step.sql", round_idx + 1), sql)];

                    let max_allowed_lock_ms = 5_000;
                    let outcome = prove_sqlite_migrations_under_replay(
                        &db_path,
                        &migration_files,
                        &workload_queries,
                        max_allowed_lock_ms,
                        2,
                    )
                    .await;

                    match expected {
                        ExpectedMigrationRound::SqlError => {
                            assert!(
                                matches!(outcome, Err(ReplayError::Sqlite(_))),
                                "round {round_idx} ({step:?}): expected ReplayError::Sqlite, got {outcome:?}"
                            );
                        }
                        ExpectedMigrationRound::Proof {
                            expect_plan_regression,
                            expect_fk_violation,
                            expected_statements,
                            expected_passed_ignoring_host_jitter,
                        } => {
                            let res = outcome.unwrap_or_else(|e| {
                                panic!("round {round_idx} ({step:?}): expected Ok, got Err({e})")
                            });

                            assert_eq!(
                                res.db_lock_proof.migration_files_applied, 1,
                                "round {round_idx} ({step:?}): migration_files_applied"
                            );
                            assert_eq!(
                                res.statements_executed, expected_statements,
                                "round {round_idx} ({step:?}): statements_executed"
                            );
                            assert!(
                                res.reader_queries_executed > 0,
                                "round {round_idx} ({step:?}): concurrent readers must execute queries"
                            );
                            assert_eq!(
                                !res.plan_regressions.is_empty(),
                                expect_plan_regression,
                                "round {round_idx} ({step:?}): plan_regressions={:?}",
                                res.plan_regressions
                            );
                            assert_eq!(
                                res.foreign_key_violations > 0,
                                expect_fk_violation,
                                "round {round_idx} ({step:?}): foreign_key_violations={}",
                                res.foreign_key_violations
                            );
                            assert_eq!(
                                res.integrity_ok, !expect_fk_violation,
                                "round {round_idx} ({step:?}): integrity_ok"
                            );

                            let lock_budget_ok = res.db_lock_proof.max_access_exclusive_ms
                                <= max_allowed_lock_ms
                                && res.db_lock_proof.blocked_queries_observed == 0;
                            assert_eq!(
                                res.db_lock_proof.passed,
                                expected_passed_ignoring_host_jitter && lock_budget_ok,
                                "round {round_idx} ({step:?}): passed verdict diverged from oracle (lock_proof={:?})",
                                res.db_lock_proof
                            );
                        }
                    }
                }

                // Optional terminal breaking DDL: dropping a table referenced by active workload
                // queries MUST fail closed during post-migration EXPLAIN verification.
                if end_with_drop_workload_table {
                    let drop_files = vec![(
                        "999_drop_orders.sql".to_string(),
                        "DROP TABLE orders;".to_string(),
                    )];
                    let drop_outcome = prove_sqlite_migrations_under_replay(
                        &db_path,
                        &drop_files,
                        &workload_queries,
                        5_000,
                        2,
                    )
                    .await;
                    assert!(
                        matches!(drop_outcome, Err(ReplayError::Sqlite(_))),
                        "dropping workload table `orders` must fail with ReplayError::Sqlite, got {drop_outcome:?}"
                    );
                }
            });
            Ok(())
        })
        .expect("SQLite MigrationProver state machine MBT passed");
}
