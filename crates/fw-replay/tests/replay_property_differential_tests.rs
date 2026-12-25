use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::net::SocketAddr;

use bytes::Bytes;
use fw_protocol::{
    sha256_hex, BehavioralDiffKind, HttpMessage, OutboundCall, RecordedExchange, ReplayCorpus,
    ReplayPolicyConfig,
};
use fw_replay::{
    evaluate_trifork_responses, scrub_body_text, scrub_headers, scrub_path_and_query,
    start_egress_stub_server, start_recording_proxy,
};
use http::header::{HeaderName, HeaderValue, CONTENT_TYPE, HOST};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use proptest::prelude::*;
use serde_json::{Map, Value};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

// ---------------------------------------------------------------------------
// Strategies for secrets, JSON trees, and HTTP cases
// ---------------------------------------------------------------------------

fn arb_email() -> impl Strategy<Value = String> {
    (
        "[a-z]{3,10}",
        "[a-z]{3,8}",
        prop_oneof![Just("com"), Just("io"), Just("org")],
    )
        .prop_map(|(user, dom, tld)| format!("{user}@{dom}.{tld}"))
}

fn arb_bearer_jwt() -> impl Strategy<Value = String> {
    (
        "[A-Za-z0-9_-]{12,24}",
        "[A-Za-z0-9_-]{16,32}",
        "[A-Za-z0-9_-]{16,32}",
    )
        .prop_map(|(h, p, s)| format!("Bearer eyJ{h}.eyJ{p}.{s}"))
}

fn arb_aws_access_key() -> impl Strategy<Value = String> {
    "[A-Z0-9]{16}".prop_map(|suffix| format!("AKIA{suffix}"))
}

fn arb_dsn_password() -> impl Strategy<Value = String> {
    ("[a-z]{3,8}", "[A-Za-z0-9]{10,20}", "[a-z]{3,8}")
        .prop_map(|(user, pass, db)| format!("postgres://{user}:{pass}@db.internal:5432/{db}"))
}

fn arb_json_leaf() -> impl Strategy<Value = Value> {
    prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        (-10_000i64..=10_000i64).prop_map(|n| Value::Number(n.into())),
        "[a-zA-Z0-9 _-]{0,20}".prop_map(Value::String),
    ]
}

fn arb_json_value() -> impl Strategy<Value = Value> {
    arb_json_leaf().prop_recursive(3, 24, 5, |inner| {
        prop_oneof![
            proptest::collection::vec(inner.clone(), 0..=4).prop_map(Value::Array),
            proptest::collection::btree_map("[a-z][a-z0-9_]{0,10}", inner, 0..=5).prop_map(|map| {
                let mut obj = Map::new();
                for (k, v) in map {
                    obj.insert(k, v);
                }
                Value::Object(obj)
            }),
        ]
    })
}

fn arb_json_object() -> impl Strategy<Value = Map<String, Value>> {
    proptest::collection::btree_map("[a-z][a-z0-9_]{0,10}", arb_json_value(), 1..=6).prop_map(
        |map| {
            let mut obj = Map::new();
            for (k, v) in map {
                obj.insert(k, v);
            }
            obj
        },
    )
}

fn single_exchange_corpus() -> ReplayCorpus {
    ReplayCorpus {
        corpus_id: "prop-corpus".to_string(),
        created_at_utc: "2026-12-04T00:00:00Z".to_string(),
        pii_scrubbed: true,
        exchanges: vec![RecordedExchange {
            exchange_id: "ex-000001".to_string(),
            recorded_at_utc: "2026-12-04T00:00:00Z".to_string(),
            inbound_request: HttpMessage {
                method: Some("GET".to_string()),
                path: Some("/v1/items".to_string()),
                status: None,
                headers: BTreeMap::new(),
                body_utf8: String::new(),
            },
            recorded_response: HttpMessage {
                method: None,
                path: None,
                status: Some(200),
                headers: BTreeMap::new(),
                body_utf8: "{}".to_string(),
            },
            outbound_calls: Vec::new(),
            sql_query_count: Some(1),
        }],
    }
}

fn json_http_msg(val: &Value) -> HttpMessage {
    HttpMessage {
        method: Some("GET".to_string()),
        path: Some("/v1/items".to_string()),
        status: Some(200),
        headers: BTreeMap::new(),
        body_utf8: serde_json::to_string(val).expect("serialize JSON"),
    }
}

/// Independent reference naive JSON diff oracle that collects every differing JSON path
/// between two JSON trees without reusing `fw-replay` internals.
fn naive_diff_paths(left: &Value, right: &Value, path: &str, out: &mut BTreeSet<String>) {
    if left == right {
        return;
    }
    match (left, right) {
        (Value::Object(lmap), Value::Object(rmap)) => {
            let keys: BTreeSet<&str> = lmap
                .keys()
                .map(String::as_str)
                .chain(rmap.keys().map(String::as_str))
                .collect();
            for k in keys {
                let child = format!("{path}.{k}");
                match (lmap.get(k), rmap.get(k)) {
                    (Some(lv), Some(rv)) => naive_diff_paths(lv, rv, &child, out),
                    _ => {
                        out.insert(child);
                    }
                }
            }
        }
        (Value::Array(larr), Value::Array(rarr)) => {
            if larr.len() != rarr.len() {
                out.insert(path.to_string());
            } else {
                for (i, (lv, rv)) in larr.iter().zip(rarr.iter()).enumerate() {
                    let elem = format!("{path}[{i}]");
                    naive_diff_paths(lv, rv, &elem, out);
                }
            }
        }
        _ => {
            out.insert(path.to_string());
        }
    }
}

fn path_covered_by_noise(path: &str, noise_paths: &BTreeSet<String>) -> bool {
    noise_paths.iter().any(|np| {
        path == np
            || path
                .strip_prefix(np.as_str())
                .is_some_and(|rest| rest.starts_with('.') || rest.starts_with('['))
    })
}

fn mutate_leaf_distinct(val: &Value) -> Value {
    match val {
        Value::Null => Value::Bool(true),
        Value::Bool(b) => Value::Bool(!b),
        Value::Number(n) => {
            let next = n.as_i64().unwrap_or(0).wrapping_add(1);
            Value::Number(next.into())
        }
        Value::String(s) => Value::String(format!("{s}_mutated")),
        Value::Array(_) => Value::String("mutated_array".to_string()),
        Value::Object(_) => Value::String("mutated_object".to_string()),
    }
}

fn is_redacted_token(val: &str) -> bool {
    val.strip_prefix("REDACTED-SHA256:").is_some_and(|hex| {
        hex.len() == 12
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    // -----------------------------------------------------------------------
    // 1. PII / Secret Scrubber Idempotency & Zero-Leakage
    // -----------------------------------------------------------------------

    #[test]
    fn prop_scrubber_idempotent_and_zero_leakage_across_channels(
        email in arb_email(),
        jwt in arb_bearer_jwt(),
        aws_key in arb_aws_access_key(),
        dsn_pass in arb_dsn_password(),
        safe_val in "[a-z0-9_-]{3,16}",
    ) {
        // A. Headers scrubbing
        let mut raw_headers = BTreeMap::new();
        raw_headers.insert("Authorization".to_string(), jwt.clone());
        raw_headers.insert("X-Amz-Security-Token".to_string(), aws_key.clone());
        raw_headers.insert("X-API-Key".to_string(), dsn_pass.clone());
        raw_headers.insert("Cookie".to_string(), format!("user={email}"));
        raw_headers.insert("X-Safe-Trace".to_string(), safe_val.clone());

        let scrubbed_h1 = scrub_headers(&raw_headers);
        let scrubbed_h2 = scrub_headers(&scrubbed_h1);
        prop_assert_eq!(&scrubbed_h1, &scrubbed_h2, "scrub_headers must be idempotent");

        for sensitive_key in ["authorization", "x-amz-security-token", "x-api-key", "cookie"] {
            let val = scrubbed_h1.get(sensitive_key).expect("present");
            prop_assert!(is_redacted_token(val), "header {sensitive_key} not redacted: {val}");
            prop_assert!(!val.contains(&jwt));
            prop_assert!(!val.contains(&aws_key));
            prop_assert!(!val.contains(&dsn_pass));
            prop_assert!(!val.contains(&email));
        }
        prop_assert_eq!(scrubbed_h1.get("x-safe-trace"), Some(&safe_val));

        // B. Path & query scrubbing
        let raw_pq = format!(
            "/v1/export?token={jwt}&api_key={aws_key}&password={dsn_pass}&secret={email}&page={safe_val}"
        );
        let scrubbed_pq1 = scrub_path_and_query(&raw_pq);
        let scrubbed_pq2 = scrub_path_and_query(&scrubbed_pq1);
        prop_assert_eq!(&scrubbed_pq1, &scrubbed_pq2, "scrub_path_and_query must be idempotent");
        prop_assert!(!scrubbed_pq1.contains(&jwt));
        prop_assert!(!scrubbed_pq1.contains(&aws_key));
        prop_assert!(!scrubbed_pq1.contains(&dsn_pass));
        prop_assert!(!scrubbed_pq1.contains(&email));
        let expected_page = format!("page={safe_val}");
        prop_assert!(scrubbed_pq1.contains(&expected_page));

        // C. JSON body scrubbing (nested objects + arrays)
        let raw_body = serde_json::json!({
            "auth": {
                "access_token": jwt,
                "api_key": aws_key,
            },
            "db": [
                {
                    "password": dsn_pass,
                    "secret": email,
                    "label": safe_val,
                }
            ]
        })
        .to_string();

        let scrubbed_b1 = scrub_body_text(&raw_body);
        let scrubbed_b2 = scrub_body_text(&scrubbed_b1);
        prop_assert_eq!(&scrubbed_b1, &scrubbed_b2, "scrub_body_text must be idempotent");
        prop_assert!(!scrubbed_b1.contains(&jwt));
        prop_assert!(!scrubbed_b1.contains(&aws_key));
        prop_assert!(!scrubbed_b1.contains(&dsn_pass));
        prop_assert!(!scrubbed_b1.contains(&email));
        prop_assert!(scrubbed_b1.contains(&safe_val));
    }

    // -----------------------------------------------------------------------
    // 2. JSON Structural Diff Reflexivity & Symmetry of Key Detection
    // -----------------------------------------------------------------------

    #[test]
    fn prop_json_diff_reflexive(v in arb_json_value()) {
        let corpus = single_exchange_corpus();
        let msg = json_http_msg(&v);
        let report = evaluate_trifork_responses(
            &corpus,
            std::slice::from_ref(&msg),
            std::slice::from_ref(&msg),
            std::slice::from_ref(&msg),
            &[Some(1)],
            &[Some(1)],
            &ReplayPolicyConfig::default(),
            None,
        );

        prop_assert!(report.deltas.is_empty(), "diff(v, v) must be empty");
        prop_assert_eq!(report.breaking_deltas, 0);
        prop_assert_eq!(report.identical_count, 1);
        prop_assert!(report.auto_masked_noise_paths.is_empty());
        prop_assert!(report.passed);
    }

    #[test]
    fn prop_json_diff_key_detection_symmetry(
        v1 in arb_json_object().prop_map(Value::Object),
        v2 in arb_json_object().prop_map(Value::Object),
    ) {
        let corpus = single_exchange_corpus();
        let policy = ReplayPolicyConfig::default();
        let m1 = json_http_msg(&v1);
        let m2 = json_http_msg(&v2);

        let forward = evaluate_trifork_responses(
            &corpus,
            std::slice::from_ref(&m1),
            std::slice::from_ref(&m1),
            std::slice::from_ref(&m2),
            &[Some(1)],
            &[Some(1)],
            &policy,
            None,
        );
        let reverse = evaluate_trifork_responses(
            &corpus,
            std::slice::from_ref(&m2),
            std::slice::from_ref(&m2),
            std::slice::from_ref(&m1),
            &[Some(1)],
            &[Some(1)],
            &policy,
            None,
        );

        let fwd_paths: BTreeSet<&str> = forward.deltas.iter().map(|d| d.json_path.as_str()).collect();
        let rev_paths: BTreeSet<&str> = reverse.deltas.iter().map(|d| d.json_path.as_str()).collect();
        prop_assert_eq!(fwd_paths, rev_paths, "differing JSON path sets must be symmetric");

        let fwd_added: BTreeSet<&str> = forward
            .deltas
            .iter()
            .filter(|d| d.kind == BehavioralDiffKind::JsonFieldAdded)
            .map(|d| d.json_path.as_str())
            .collect();
        let rev_removed: BTreeSet<&str> = reverse
            .deltas
            .iter()
            .filter(|d| d.kind == BehavioralDiffKind::JsonFieldRemoved)
            .map(|d| d.json_path.as_str())
            .collect();
        prop_assert_eq!(fwd_added, rev_removed, "added in (v1->v2) must equal removed in (v2->v1)");

        let fwd_removed: BTreeSet<&str> = forward
            .deltas
            .iter()
            .filter(|d| d.kind == BehavioralDiffKind::JsonFieldRemoved)
            .map(|d| d.json_path.as_str())
            .collect();
        let rev_added: BTreeSet<&str> = reverse
            .deltas
            .iter()
            .filter(|d| d.kind == BehavioralDiffKind::JsonFieldAdded)
            .map(|d| d.json_path.as_str())
            .collect();
        prop_assert_eq!(fwd_removed, rev_added, "removed in (v1->v2) must equal added in (v2->v1)");
    }

    // -----------------------------------------------------------------------
    // 3. Differential Test: Tri-Fork Noise Cancellation vs Naive Diff Oracle
    // -----------------------------------------------------------------------

    #[test]
    fn prop_differential_trifork_noise_cancellation_vs_naive_oracle(
        stable_tree in arb_json_object(),
        noise_val_a in "[a-z0-9]{6,12}",
        noise_val_b in "[a-z0-9]{6,12}",
        noise_val_cand in "[a-z0-9]{6,12}",
        nested_noise_a in 0i64..1000i64,
        nested_noise_b in 1000i64..2000i64,
        nested_noise_c in 2000i64..3000i64,
        inject_regression in any::<bool>(),
        regression_key_idx in any::<usize>(),
    ) {
        prop_assume!(noise_val_a != noise_val_b);

        // Build Base-A, Base-B, and Candidate trees sharing `stable_tree` plus injected dynamic noise.
        let mut base_a_map = stable_tree.clone();
        let mut base_b_map = stable_tree.clone();
        let mut cand_map = stable_tree.clone();

        // Inject top-level and nested dynamic noise fields (differing between Base-A and Base-B).
        base_a_map.insert("_noise_req_id".to_string(), Value::String(noise_val_a));
        base_b_map.insert("_noise_req_id".to_string(), Value::String(noise_val_b));
        cand_map.insert("_noise_req_id".to_string(), Value::String(noise_val_cand));

        base_a_map.insert(
            "_noise_meta".to_string(),
            serde_json::json!({ "ts_ms": nested_noise_a, "stable_tag": "ok" }),
        );
        base_b_map.insert(
            "_noise_meta".to_string(),
            serde_json::json!({ "ts_ms": nested_noise_b, "stable_tag": "ok" }),
        );
        cand_map.insert(
            "_noise_meta".to_string(),
            serde_json::json!({ "ts_ms": nested_noise_c, "stable_tag": "ok" }),
        );

        let mut injected_reg_path: Option<String> = None;
        if inject_regression {
            let stable_keys: Vec<String> = stable_tree.keys().cloned().collect();
            let chosen_key = &stable_keys[regression_key_idx % stable_keys.len()];
            let mutated = mutate_leaf_distinct(&stable_tree[chosen_key]);
            cand_map.insert(chosen_key.clone(), mutated);
            injected_reg_path = Some(format!("$.{chosen_key}"));
        }

        let val_a = Value::Object(base_a_map);
        let val_b = Value::Object(base_b_map);
        let val_cand = Value::Object(cand_map);

        // Independent reference oracle:
        // noise = naive_diff(base_a, base_b)
        // raw_cand_diff = naive_diff(base_a, candidate)
        // expected_signal = raw_cand_diff \ noise
        let mut oracle_noise = BTreeSet::new();
        naive_diff_paths(&val_a, &val_b, "$", &mut oracle_noise);

        let mut oracle_raw_cand = BTreeSet::new();
        naive_diff_paths(&val_a, &val_cand, "$", &mut oracle_raw_cand);

        let oracle_signal: BTreeSet<String> = oracle_raw_cand
            .into_iter()
            .filter(|p| !path_covered_by_noise(p, &oracle_noise))
            .collect();

        let corpus = single_exchange_corpus();
        let report = evaluate_trifork_responses(
            &corpus,
            &[json_http_msg(&val_a)],
            &[json_http_msg(&val_b)],
            &[json_http_msg(&val_cand)],
            &[Some(1)],
            &[Some(1)],
            &ReplayPolicyConfig::default(),
            None,
        );

        let actual_noise: BTreeSet<String> =
            report.auto_masked_noise_paths.iter().cloned().collect();
        let actual_deltas: BTreeSet<String> =
            report.deltas.iter().map(|d| d.json_path.clone()).collect();

        // Noise set and post-subtraction signal set MUST match the independent reference oracle.
        prop_assert_eq!(&actual_noise, &oracle_noise);
        prop_assert_eq!(&actual_deltas, &oracle_signal);

        // Noise paths MUST be masked and NEVER leak into reported deltas.
        prop_assert!(actual_noise.contains("$._noise_req_id"));
        prop_assert!(actual_noise.contains("$._noise_meta.ts_ms"));
        prop_assert!(!actual_deltas.contains("$._noise_req_id"));
        prop_assert!(!actual_deltas.contains("$._noise_meta.ts_ms"));

        match injected_reg_path {
            Some(reg_path) => {
                prop_assert!(
                    actual_deltas.contains(&reg_path),
                    "injected regression at {reg_path} must be caught; got {actual_deltas:?}"
                );
                prop_assert!(!report.passed);
                prop_assert!(report.breaking_deltas >= 1);
            }
            None => {
                prop_assert!(actual_deltas.is_empty());
                prop_assert!(report.passed);
                prop_assert_eq!(report.breaking_deltas, 0);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 4. Live HTTP Recording Proxy + Egress Stub Server Differential Test
// ---------------------------------------------------------------------------

struct EphemeralUpstream {
    addr: SocketAddr,
    shutdown_tx: Option<watch::Sender<bool>>,
    task: Option<JoinHandle<()>>,
}

impl EphemeralUpstream {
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

impl Drop for EphemeralUpstream {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

async fn spawn_deterministic_upstream() -> EphemeralUpstream {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind upstream");
    let addr = listener.local_addr().expect("upstream local_addr");
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { continue };
                    let _ = stream.set_nodelay(true);
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req: Request<Incoming>| async move {
                            let method = req.method().as_str().to_string();
                            let pq = req
                                .uri()
                                .path_and_query()
                                .map(|v| v.as_str().to_string())
                                .unwrap_or_else(|| "/".to_string());
                            let req_body = req
                                .into_body()
                                .collect()
                                .await
                                .map(|c| c.to_bytes())
                                .unwrap_or_default();
                            let req_sha = sha256_hex(&req_body);
                            let status = if pq.contains("created") {
                                StatusCode::CREATED
                            } else if pq.contains("missing") {
                                StatusCode::NOT_FOUND
                            } else {
                                StatusCode::OK
                            };
                            let payload = serde_json::json!({
                                "echo_method": method,
                                "echo_path": pq,
                                "req_sha256": req_sha,
                                "req_len": req_body.len(),
                            })
                            .to_string();
                            let resp = Response::builder()
                                .status(status)
                                .header(CONTENT_TYPE, "application/json")
                                .header("x-upstream-tag", "live-v1")
                                .body(Full::new(Bytes::from(payload)))
                                .expect("build upstream response");
                            Ok::<_, Infallible>(resp)
                        });
                        let _ = hyper::server::conn::http1::Builder::new()
                            .serve_connection(io, svc)
                            .await;
                    });
                }
            }
        }
    });

    EphemeralUpstream {
        addr,
        shutdown_tx: Some(shutdown_tx),
        task: Some(task),
    }
}

async fn send_raw_http(
    addr: SocketAddr,
    method: &str,
    path_and_query: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, BTreeMap<String, String>, String) {
    let stream = TcpStream::connect(addr).await.expect("connect");
    let _ = stream.set_nodelay(true);
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let mut builder = Request::builder()
        .method(Method::from_bytes(method.as_bytes()).expect("valid method"))
        .uri(path_and_query);
    {
        let hdrs = builder.headers_mut().expect("headers_mut");
        hdrs.insert(
            HOST,
            HeaderValue::from_str(&addr.to_string()).expect("host hdr"),
        );
        hdrs.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        for (k, v) in headers {
            hdrs.insert(
                HeaderName::from_bytes(k.as_bytes()).expect("hdr name"),
                HeaderValue::from_str(v).expect("hdr val"),
            );
        }
    }

    let req = builder
        .body(Full::new(Bytes::from(body.to_string())))
        .expect("build req");
    let resp = sender.send_request(req).await.expect("send req");
    let status = resp.status().as_u16();
    let mut out_headers = BTreeMap::new();
    for (k, v) in resp.headers() {
        out_headers.insert(
            k.as_str().to_ascii_lowercase(),
            v.to_str().unwrap_or_default().to_string(),
        );
    }
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect resp")
        .to_bytes();
    (
        status,
        out_headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

#[derive(Debug, Clone)]
struct HttpCase {
    method: String,
    path_and_query: String,
    body_json: String,
}

fn arb_http_cases() -> impl Strategy<Value = Vec<HttpCase>> {
    let case_strat = (
        prop_oneof![
            Just("GET".to_string()),
            Just("POST".to_string()),
            Just("PUT".to_string()),
            Just("DELETE".to_string()),
        ],
        prop_oneof![
            Just("items".to_string()),
            Just("created".to_string()),
            Just("missing".to_string()),
            Just("orders".to_string()),
        ],
        "[a-z0-9]{2,8}",
        0i64..=500i64,
        any::<bool>(),
    )
        .prop_map(|(method, seg, slug, amount, flag)| {
            let path_and_query = format!("/api/{seg}/{slug}?v=1");
            let body_json = if method == "GET" || method == "DELETE" {
                String::new()
            } else {
                serde_json::json!({
                    "slug": slug,
                    "amount": amount,
                    "flag": flag,
                })
                .to_string()
            };
            HttpCase {
                method,
                path_and_query,
                body_json,
            }
        });

    proptest::collection::vec(case_strat, 2..=6)
}

#[test]
fn differential_live_recording_proxy_vs_offline_stub_server_replay() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig::with_cases(16));
    let strat = arb_http_cases();

    runner
        .run(&strat, |cases| {
            rt.block_on(async {
                // 1. Start live upstream and recording reverse proxy.
                let upstream = spawn_deterministic_upstream().await;
                let upstream_origin = upstream.origin();
                let proxy = start_recording_proxy(
                    "127.0.0.1:0".parse().expect("bind addr"),
                    upstream_origin.clone(),
                    false,
                )
                .await
                .expect("start recording proxy");
                let proxy_addr = proxy.local_addr();

                // 2. Drive randomized HTTP traffic through the live recording proxy.
                let mut live_responses = Vec::with_capacity(cases.len());
                for case in &cases {
                    let resp = send_raw_http(
                        proxy_addr,
                        &case.method,
                        &case.path_and_query,
                        &[],
                        &case.body_json,
                    )
                    .await;
                    live_responses.push(resp);
                }

                // 3. Snapshot corpus and shut down both live upstream and recording proxy.
                let corpus = proxy.snapshot_corpus("diff-live-vs-stub");
                proxy.shutdown();
                upstream.shutdown();

                assert_eq!(corpus.exchanges.len(), cases.len());

                // 4. Convert recorded exchanges into OutboundCall stubs for offline stub server.
                let stubs: Vec<OutboundCall> = corpus
                    .exchanges
                    .iter()
                    .map(|ex| OutboundCall {
                        target_origin: "https://api.downstream.test".to_string(),
                        method: ex
                            .inbound_request
                            .method
                            .clone()
                            .unwrap_or_else(|| "GET".to_string()),
                        path_and_query: ex
                            .inbound_request
                            .path
                            .clone()
                            .unwrap_or_else(|| "/".to_string()),
                        request_body_sha256: sha256_hex(ex.inbound_request.body_utf8.as_bytes()),
                        status: ex.recorded_response.status.unwrap_or(200),
                        response_headers: ex.recorded_response.headers.clone(),
                        response_body_utf8: ex.recorded_response.body_utf8.clone(),
                    })
                    .collect();

                let stub_server =
                    start_egress_stub_server("127.0.0.1:0".parse().expect("bind stub addr"), stubs)
                        .await
                        .expect("start egress stub server");
                let stub_addr = stub_server.local_addr();

                // 5. Replay the exact same sequence against the offline stub server and compare.
                for (case, (live_status, live_hdrs, live_body)) in
                    cases.iter().zip(live_responses.iter())
                {
                    let (stub_status, stub_hdrs, stub_body) = send_raw_http(
                        stub_addr,
                        &case.method,
                        &case.path_and_query,
                        &[("x-forgeway-target-origin", "https://api.downstream.test")],
                        &case.body_json,
                    )
                    .await;

                    assert_eq!(
                        stub_status, *live_status,
                        "status mismatch for {} {}",
                        case.method, case.path_and_query
                    );
                    assert_eq!(
                        stub_hdrs.get("x-upstream-tag"),
                        live_hdrs.get("x-upstream-tag")
                    );
                    let live_json: Value = serde_json::from_str(live_body).expect("live json");
                    let stub_json: Value = serde_json::from_str(&stub_body).expect("stub json");
                    assert_eq!(stub_json, live_json, "JSON body mismatch");
                }

                assert_eq!(stub_server.matched_calls(), cases.len());
                assert_eq!(stub_server.unmatched_blocked_calls(), 0);

                // 6. Unrecorded egress call MUST be blocked with HTTP 599.
                let (blocked_status, _, _) = send_raw_http(
                    stub_addr,
                    "GET",
                    "/never-recorded-endpoint",
                    &[("x-forgeway-target-origin", "https://api.downstream.test")],
                    "",
                )
                .await;
                assert_eq!(blocked_status, 599);
                assert_eq!(stub_server.unmatched_blocked_calls(), 1);

                stub_server.shutdown();
            });
            Ok(())
        })
        .expect("differential proxy vs stub server test passed");
}

#[test]
fn differential_live_proxy_with_pii_scrubbing_preserves_live_response_and_scrubs_corpus() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    rt.block_on(async {
        let upstream = spawn_deterministic_upstream().await;
        let proxy = start_recording_proxy(
            "127.0.0.1:0".parse().expect("bind addr"),
            upstream.origin(),
            true,
        )
        .await
        .expect("start scrubbing proxy");

        let jwt = "Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjMifQ.secret_sig_999";
        let aws_key = "AKIAIOSFODNN7EXAMPLE";
        let (status, _, live_body) = send_raw_http(
            proxy.local_addr(),
            "POST",
            "/v1/login?api_key=AKIAIOSFODNN7EXAMPLE",
            &[("authorization", jwt)],
            r#"{"password":"super-secret-dsn-pass","user":"alice"}"#,
        )
        .await;
        assert_eq!(status, 200);
        // Live upstream received the full unredacted request path.
        assert!(live_body.contains(aws_key));

        let corpus = proxy.snapshot_corpus("scrubbed-live");
        assert_eq!(corpus.exchanges.len(), 1);
        let recorded_req = serde_json::to_string(&corpus.exchanges[0].inbound_request)
            .expect("serialize recorded inbound_request");
        assert!(!recorded_req.contains(jwt));
        assert!(!recorded_req.contains(aws_key));
        assert!(!recorded_req.contains("super-secret-dsn-pass"));
        assert!(recorded_req.contains("REDACTED-SHA256:"));
        assert!(recorded_req.contains("alice"));

        proxy.shutdown();
        upstream.shutdown();
    });
}
