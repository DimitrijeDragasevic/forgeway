use std::collections::BTreeMap;
use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use fw_protocol::{
    sha256_hex, BehavioralDiffKind, DbLockProof, HttpMessage, OutboundCall, RecordedExchange,
    ReplayCorpus, ReplayPolicyConfig,
};
use fw_replay::{
    evaluate_trifork_responses, load_corpus, run_trifork_proof_live, save_corpus, scrub_headers,
    start_egress_stub_server, start_recording_proxy,
};
use http::header::{HeaderName, HeaderValue, CONTENT_TYPE, HOST};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

struct EphemeralTestServer {
    addr: SocketAddr,
    shutdown_tx: Option<watch::Sender<bool>>,
    task: Option<JoinHandle<()>>,
}

impl EphemeralTestServer {
    fn origin(&self) -> String {
        format!("http://{}", self.addr)
    }
}

impl Drop for EphemeralTestServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

async fn spawn_test_server<F, Fut>(handler: F) -> EphemeralTestServer
where
    F: Fn(Request<Incoming>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Response<Full<Bytes>>> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local addr");
    let handler = Arc::new(handler);
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => break,
                accepted = listener.accept() => {
                    let (stream, _) = match accepted {
                        Ok(pair) => pair,
                        Err(_) => continue,
                    };
                    let _ = stream.set_nodelay(true);
                    let h = Arc::clone(&handler);
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req| {
                            let h = Arc::clone(&h);
                            async move { Ok::<_, Infallible>(h(req).await) }
                        });
                        let _ = hyper::server::conn::http1::Builder::new()
                            .serve_connection(io, svc)
                            .await;
                    });
                }
            }
        }
    });

    EphemeralTestServer {
        addr,
        shutdown_tx: Some(shutdown_tx),
        task: Some(task),
    }
}

async fn raw_http1_call(
    addr: SocketAddr,
    method: Method,
    path_and_query: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, BTreeMap<String, String>, String) {
    let stream = TcpStream::connect(addr).await.expect("connect test client");
    let _ = stream.set_nodelay(true);
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("http1 handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let mut builder = Request::builder().method(method).uri(path_and_query);
    {
        let hdrs = builder.headers_mut().expect("headers mut");
        hdrs.insert(
            HOST,
            HeaderValue::from_str(&addr.to_string()).expect("host header"),
        );
        for (k, v) in headers {
            hdrs.insert(
                HeaderName::from_bytes(k.as_bytes()).expect("header name"),
                HeaderValue::from_str(v).expect("header val"),
            );
        }
    }

    let req = builder
        .body(Full::new(Bytes::from(body.to_string())))
        .expect("build request");
    let resp = sender.send_request(req).await.expect("send request");
    let status = resp.status().as_u16();
    let mut resp_headers = BTreeMap::new();
    for (k, v) in resp.headers() {
        resp_headers.insert(
            k.as_str().to_ascii_lowercase(),
            v.to_str().unwrap_or_default().to_string(),
        );
    }
    let body_bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_utf8 = String::from_utf8_lossy(&body_bytes).into_owned();
    (status, resp_headers, body_utf8)
}

#[test]
fn scrub_redacts_all_sensitive_headers_deterministically_and_persists_corpus() {
    let mut raw = BTreeMap::new();
    raw.insert(
        "Authorization".to_string(),
        "Bearer sk_live_super_secret".to_string(),
    );
    raw.insert(
        "Proxy-Authorization".to_string(),
        "Basic dXNlcjpwYXNz".to_string(),
    );
    raw.insert("Cookie".to_string(), "sid=prod_cookie_99".to_string());
    raw.insert(
        "Set-Cookie".to_string(),
        "sid=prod_cookie_99; HttpOnly".to_string(),
    );
    raw.insert("X-API-Key".to_string(), "ak_live_12345".to_string());
    raw.insert("X-Auth-Token".to_string(), "tok_secret_abc".to_string());
    raw.insert("Content-Type".to_string(), "application/json".to_string());

    let scrubbed = scrub_headers(&raw);
    let expected_auth = format!(
        "REDACTED-SHA256:{}",
        &sha256_hex(b"Bearer sk_live_super_secret")[..12]
    );
    assert_eq!(scrubbed.get("authorization"), Some(&expected_auth));
    assert!(scrubbed["proxy-authorization"].starts_with("REDACTED-SHA256:"));
    assert!(scrubbed["cookie"].starts_with("REDACTED-SHA256:"));
    assert!(scrubbed["set-cookie"].starts_with("REDACTED-SHA256:"));
    assert!(scrubbed["x-api-key"].starts_with("REDACTED-SHA256:"));
    assert!(scrubbed["x-auth-token"].starts_with("REDACTED-SHA256:"));
    assert_eq!(
        scrubbed.get("content-type"),
        Some(&"application/json".to_string())
    );

    // Idempotence check
    assert_eq!(scrub_headers(&scrubbed), scrubbed);

    // Save & load corpus roundtrip
    let digest = sha256_hex(b"roundtrip");
    let unique_dir = std::env::temp_dir().join(format!(
        "fw-replay-corpus-test-{}-{}",
        std::process::id(),
        &digest[..8]
    ));
    let corpus_path = unique_dir.join("nested").join("corpus.json");
    let corpus = ReplayCorpus {
        corpus_id: "corpus-001".to_string(),
        created_at_utc: "2026-11-27T00:00:00Z".to_string(),
        pii_scrubbed: true,
        exchanges: vec![RecordedExchange {
            exchange_id: "ex-000001".to_string(),
            recorded_at_utc: "2026-11-27T00:00:00Z".to_string(),
            inbound_request: HttpMessage {
                method: Some("GET".to_string()),
                path: Some("/v1/profile".to_string()),
                status: None,
                headers: scrubbed,
                body_utf8: String::new(),
            },
            recorded_response: HttpMessage {
                method: None,
                path: None,
                status: Some(200),
                headers: BTreeMap::new(),
                body_utf8: r#"{"ok":true}"#.to_string(),
            },
            outbound_calls: Vec::new(),
            sql_query_count: Some(2),
        }],
    };

    save_corpus(&corpus_path, &corpus).expect("save corpus");
    let loaded = load_corpus(&corpus_path).expect("load corpus");
    let _ = std::fs::remove_dir_all(&unique_dir);

    assert_eq!(loaded.corpus_id, "corpus-001");
    assert!(loaded.pii_scrubbed);
    assert_eq!(loaded.exchanges.len(), 1);
    assert_eq!(loaded.exchanges[0].sql_query_count, Some(2));
}

#[tokio::test]
async fn live_recording_proxy_captures_traffic_forwards_auth_and_scrubs_pii() {
    let upstream = spawn_test_server(|req| async move {
        let method = req.method().as_str().to_string();
        let pq = req
            .uri()
            .path_and_query()
            .map(|x| x.as_str().to_string())
            .unwrap_or_else(|| "/".to_string());
        let auth = req
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let cookie = req
            .headers()
            .get("cookie")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();

        let body_bytes = req
            .into_body()
            .collect()
            .await
            .expect("upstream req body")
            .to_bytes();
        let req_body = String::from_utf8_lossy(&body_bytes).into_owned();

        // Upstream verifies it received the real unredacted credentials on the wire
        let authenticated = auth == "Bearer real_prod_jwt" && cookie == "session=live_cookie_42";

        let payload = serde_json::json!({
            "authenticated": authenticated,
            "method": method,
            "path": pq,
            "echo": req_body,
        })
        .to_string();

        Response::builder()
            .status(if authenticated {
                StatusCode::CREATED
            } else {
                StatusCode::UNAUTHORIZED
            })
            .header(CONTENT_TYPE, "application/json")
            .header("x-fw-sql-queries", "5")
            .header("set-cookie", "session=rotated_cookie_99; HttpOnly")
            .body(Full::new(Bytes::from(payload)))
            .expect("upstream response")
    })
    .await;

    let proxy = start_recording_proxy(
        "127.0.0.1:0".parse().expect("socket addr"),
        upstream.origin(),
        true,
    )
    .await
    .expect("start recording proxy");

    let (status, resp_headers, resp_body) = raw_http1_call(
        proxy.local_addr,
        Method::POST,
        "/v1/checkout?currency=USD",
        &[
            ("Authorization", "Bearer real_prod_jwt"),
            ("Cookie", "session=live_cookie_42"),
            ("Content-Type", "application/json"),
        ],
        r#"{"sku":"pro-plan","qty":2}"#,
    )
    .await;

    assert_eq!(status, 201);
    assert_eq!(
        resp_headers.get("set-cookie").map(String::as_str),
        Some("session=rotated_cookie_99; HttpOnly")
    );
    let resp_json: serde_json::Value = serde_json::from_str(&resp_body).expect("json body");
    assert_eq!(resp_json["authenticated"], serde_json::json!(true));
    assert_eq!(
        resp_json["path"],
        serde_json::json!("/v1/checkout?currency=USD")
    );

    let snapshot = proxy.snapshot_corpus("checkout-capture");
    assert_eq!(snapshot.corpus_id, "checkout-capture");
    assert!(snapshot.pii_scrubbed);
    assert_eq!(snapshot.exchanges.len(), 1);

    let ex = &snapshot.exchanges[0];
    assert_eq!(ex.inbound_request.method.as_deref(), Some("POST"));
    assert_eq!(
        ex.inbound_request.path.as_deref(),
        Some("/v1/checkout?currency=USD")
    );
    assert_eq!(
        ex.inbound_request.body_utf8,
        r#"{"sku":"pro-plan","qty":2}"#
    );
    assert_eq!(ex.sql_query_count, Some(5));
    assert_eq!(ex.recorded_response.status, Some(201));

    // Verify PII headers were scrubbed in the recorded corpus!
    let rec_auth = ex
        .inbound_request
        .headers
        .get("authorization")
        .expect("recorded auth");
    let rec_cookie = ex
        .inbound_request
        .headers
        .get("cookie")
        .expect("recorded cookie");
    let rec_set_cookie = ex
        .recorded_response
        .headers
        .get("set-cookie")
        .expect("recorded set-cookie");

    assert!(rec_auth.starts_with("REDACTED-SHA256:"));
    assert!(!rec_auth.contains("real_prod_jwt"));
    assert!(rec_cookie.starts_with("REDACTED-SHA256:"));
    assert!(!rec_cookie.contains("live_cookie_42"));
    assert!(rec_set_cookie.starts_with("REDACTED-SHA256:"));
    assert!(!rec_set_cookie.contains("rotated_cookie_99"));

    proxy.shutdown();
}

#[tokio::test]
async fn live_egress_stub_server_matches_stubs_and_seals_unrecorded_egress_with_599() {
    let body_charge_small = r#"{"amount":1000,"currency":"usd"}"#;
    let body_charge_large = r#"{"amount":9500,"currency":"usd"}"#;

    let mut stripe_headers = BTreeMap::new();
    stripe_headers.insert("content-type".to_string(), "application/json".to_string());
    stripe_headers.insert("x-stripe-stub".to_string(), "recorded".to_string());

    let stubs = vec![
        OutboundCall {
            target_origin: "https://api.stripe.com".to_string(),
            method: "POST".to_string(),
            path_and_query: "/v1/charges".to_string(),
            request_body_sha256: sha256_hex(body_charge_small.as_bytes()),
            status: 200,
            response_headers: stripe_headers.clone(),
            response_body_utf8: r#"{"id":"ch_small_1000","paid":true}"#.to_string(),
        },
        OutboundCall {
            target_origin: "https://api.stripe.com".to_string(),
            method: "POST".to_string(),
            path_and_query: "/v1/charges".to_string(),
            request_body_sha256: sha256_hex(body_charge_large.as_bytes()),
            status: 200,
            response_headers: stripe_headers,
            response_body_utf8: r#"{"id":"ch_large_9500","paid":true}"#.to_string(),
        },
        OutboundCall {
            target_origin: "https://api.openai.com".to_string(),
            method: "GET".to_string(),
            path_and_query: "/v1/models".to_string(),
            request_body_sha256: sha256_hex(b""),
            status: 200,
            response_headers: BTreeMap::from([(
                "content-type".to_string(),
                "application/json".to_string(),
            )]),
            response_body_utf8: r#"{"choice":"first_turn"}"#.to_string(),
        },
        OutboundCall {
            target_origin: "https://api.openai.com".to_string(),
            method: "GET".to_string(),
            path_and_query: "/v1/models".to_string(),
            request_body_sha256: sha256_hex(b""),
            status: 200,
            response_headers: BTreeMap::from([(
                "content-type".to_string(),
                "application/json".to_string(),
            )]),
            response_body_utf8: r#"{"choice":"second_turn"}"#.to_string(),
        },
    ];

    let stub_handle = start_egress_stub_server("127.0.0.1:0".parse().unwrap(), stubs)
        .await
        .expect("start egress stub server");

    // 1. Primary index match out-of-order by exact target origin + request_body_sha256
    let (st1, hdr1, b1) = raw_http1_call(
        stub_handle.local_addr,
        Method::POST,
        "/v1/charges",
        &[
            ("content-type", "application/json"),
            ("x-forgeway-target-origin", "https://api.stripe.com"),
        ],
        body_charge_large,
    )
    .await;
    assert_eq!(st1, 200);
    assert_eq!(
        hdr1.get("x-stripe-stub").map(String::as_str),
        Some("recorded")
    );
    assert_eq!(b1, r#"{"id":"ch_large_9500","paid":true}"#);

    let (st2, _, b2) = raw_http1_call(
        stub_handle.local_addr,
        Method::POST,
        "/v1/charges",
        &[
            ("content-type", "application/json"),
            ("x-forgeway-target-origin", "https://api.stripe.com"),
        ],
        body_charge_small,
    )
    .await;
    assert_eq!(st2, 200);
    assert_eq!(b2, r#"{"id":"ch_small_1000","paid":true}"#);

    // 1b. Mutating POST with modified body or missing origin MUST fail closed with HTTP 599
    let (st_mut_bad_body, _, _) = raw_http1_call(
        stub_handle.local_addr,
        Method::POST,
        "/v1/charges",
        &[
            ("content-type", "application/json"),
            ("x-forgeway-target-origin", "https://api.stripe.com"),
        ],
        r#"{"amount":999999,"currency":"usd"}"#,
    )
    .await;
    assert_eq!(st_mut_bad_body, 599);

    let (st_mut_no_origin, _, _) = raw_http1_call(
        stub_handle.local_addr,
        Method::POST,
        "/v1/charges",
        &[("content-type", "application/json")],
        body_charge_small,
    )
    .await;
    assert_eq!(st_mut_no_origin, 599);

    // 2. Safe GET sequential consumption + repeat-last behavior
    let (_, _, llm1) = raw_http1_call(
        stub_handle.local_addr,
        Method::GET,
        "/v1/models",
        &[("x-forgeway-target-origin", "https://api.openai.com")],
        "",
    )
    .await;
    assert_eq!(llm1, r#"{"choice":"first_turn"}"#);

    let (_, _, llm2) = raw_http1_call(
        stub_handle.local_addr,
        Method::GET,
        "/v1/models",
        &[("x-forgeway-target-origin", "https://api.openai.com")],
        "",
    )
    .await;
    assert_eq!(llm2, r#"{"choice":"second_turn"}"#);

    let (_, _, llm3) = raw_http1_call(
        stub_handle.local_addr,
        Method::GET,
        "/v1/models",
        &[("x-forgeway-target-origin", "https://api.openai.com")],
        "",
    )
    .await;
    assert_eq!(llm3, r#"{"choice":"second_turn"}"#);

    // 3. Unrecorded egress is sealed with HTTP 599
    let (st_blocked, _, body_blocked) = raw_http1_call(
        stub_handle.local_addr,
        Method::POST,
        "/v1/unrecorded_webhook",
        &[("x-forgeway-target-origin", "https://hooks.evil.example")],
        r#"{"leak":true}"#,
    )
    .await;
    assert_eq!(st_blocked, 599);
    assert_eq!(
        body_blocked,
        r#"{"error":"forgeway_network_sealed_unrecorded_egress"}"#
    );

    assert_eq!(stub_handle.matched_calls(), 5);
    assert_eq!(stub_handle.unmatched_blocked_calls(), 3);

    stub_handle.shutdown();
}

fn sample_checkout_corpus() -> ReplayCorpus {
    ReplayCorpus {
        corpus_id: "trifork-live-suite".to_string(),
        created_at_utc: "2026-11-27T00:00:00Z".to_string(),
        pii_scrubbed: true,
        exchanges: vec![RecordedExchange {
            exchange_id: "ex-000001".to_string(),
            recorded_at_utc: "2026-11-27T00:00:00Z".to_string(),
            inbound_request: HttpMessage {
                method: Some("POST".to_string()),
                path: Some("/api/v1/orders/quote".to_string()),
                status: None,
                headers: BTreeMap::from([(
                    "content-type".to_string(),
                    "application/json".to_string(),
                )]),
                body_utf8: r#"{"item_id":"sku_99","qty":3}"#.to_string(),
            },
            recorded_response: HttpMessage::default(),
            outbound_calls: Vec::new(),
            sql_query_count: Some(3),
        }],
    }
}

#[tokio::test]
async fn live_trifork_subtracts_uuid_timestamp_noise_and_allows_additive_schema_change() {
    let seq_a = Arc::new(AtomicU64::new(100));
    let base_a = spawn_test_server(move |_req| {
        let n = seq_a.fetch_add(1, Ordering::Relaxed);
        async move {
            let body = serde_json::json!({
                "request_id": format!("uuid-base-a-{n}"),
                "total_cents": 4500,
                "currency": "USD",
                "items": [
                    {
                        "sku": "sku_99",
                        "updated_at": format!("2026-11-27T14:00:{n:02}Z")
                    }
                ]
            })
            .to_string();
            Response::builder()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, "application/json")
                .header("x-fw-sql-queries", "3")
                .body(Full::new(Bytes::from(body)))
                .unwrap()
        }
    })
    .await;

    let seq_b = Arc::new(AtomicU64::new(500));
    let base_b = spawn_test_server(move |_req| {
        let n = seq_b.fetch_add(1, Ordering::Relaxed);
        async move {
            let body = serde_json::json!({
                "request_id": format!("uuid-base-b-{n}"),
                "total_cents": 4500,
                "currency": "USD",
                "items": [
                    {
                        "sku": "sku_99",
                        "updated_at": format!("2026-11-27T15:30:{n:02}Z")
                    }
                ]
            })
            .to_string();
            Response::builder()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, "application/json")
                .header("x-fw-sql-queries", "3")
                .body(Full::new(Bytes::from(body)))
                .unwrap()
        }
    })
    .await;

    // Candidate emits its own dynamic UUID/timestamp AND adds a backward-compatible field
    let candidate = spawn_test_server(|_req| async move {
        let body = serde_json::json!({
            "request_id": "uuid-candidate-999",
            "total_cents": 4500,
            "currency": "USD",
            "loyalty_points_earned": 45,
            "items": [
                {
                    "sku": "sku_99",
                    "updated_at": "2026-11-27T16:45:09Z"
                }
            ]
        })
        .to_string();
        Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/json")
            .header("x-fw-sql-queries", "4") // +1 query <= max_added_queries_per_req (2)
            .body(Full::new(Bytes::from(body)))
            .unwrap()
    })
    .await;

    let corpus = sample_checkout_corpus();
    let policy = ReplayPolicyConfig::default();

    let report = run_trifork_proof_live(
        &corpus,
        &base_a.origin(),
        &base_b.origin(),
        &candidate.origin(),
        &policy,
        None,
    )
    .await
    .expect("run live trifork proof");

    assert!(
        report.passed,
        "expected additive schema change with masked noise to pass"
    );
    assert_eq!(report.total_exchanges, 1);
    assert_eq!(report.breaking_deltas, 0);
    assert_eq!(
        report.auto_masked_noise_paths,
        vec![
            "$.items[0].updated_at".to_string(),
            "$.request_id".to_string(),
        ]
    );
    assert_eq!(report.deltas.len(), 1);
    assert_eq!(report.deltas[0].kind, BehavioralDiffKind::JsonFieldAdded);
    assert_eq!(report.deltas[0].json_path, "$.loyalty_points_earned");
    assert!(!report.deltas[0].is_breaking);
    assert_eq!(report.base_sql_queries, 3);
    assert_eq!(report.candidate_sql_queries, 4);
}

#[tokio::test]
async fn live_trifork_catches_price_mutation_and_schema_field_removal() {
    let base_a = spawn_test_server(|_req| async move {
        let body = serde_json::json!({
            "request_id": "uuid-a-1",
            "total_cents": 4500,
            "currency": "USD"
        })
        .to_string();
        Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/json")
            .header("x-fw-sql-queries", "3")
            .body(Full::new(Bytes::from(body)))
            .unwrap()
    })
    .await;

    let base_b = spawn_test_server(|_req| async move {
        let body = serde_json::json!({
            "request_id": "uuid-b-2",
            "total_cents": 4500,
            "currency": "USD"
        })
        .to_string();
        Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/json")
            .header("x-fw-sql-queries", "3")
            .body(Full::new(Bytes::from(body)))
            .unwrap()
    })
    .await;

    // Candidate drops `currency` and changes `total_cents` from 4500 -> 4050
    let candidate = spawn_test_server(|_req| async move {
        let body = serde_json::json!({
            "request_id": "uuid-cand-3",
            "total_cents": 4050
        })
        .to_string();
        Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/json")
            .header("x-fw-sql-queries", "3")
            .body(Full::new(Bytes::from(body)))
            .unwrap()
    })
    .await;

    let corpus = sample_checkout_corpus();
    let policy = ReplayPolicyConfig::default();

    let report = run_trifork_proof_live(
        &corpus,
        &base_a.origin(),
        &base_b.origin(),
        &candidate.origin(),
        &policy,
        None,
    )
    .await
    .expect("run live trifork proof");

    assert!(!report.passed);
    assert_eq!(
        report.auto_masked_noise_paths,
        vec!["$.request_id".to_string()]
    );
    assert_eq!(report.breaking_deltas, 2);
    assert!(report.deltas.iter().any(|d| {
        d.kind == BehavioralDiffKind::JsonFieldRemoved
            && d.json_path == "$.currency"
            && d.is_breaking
    }));
    assert!(report.deltas.iter().any(|d| {
        d.kind == BehavioralDiffKind::JsonValueChanged
            && d.json_path == "$.total_cents"
            && d.is_breaking
    }));
}

#[tokio::test]
async fn live_trifork_catches_n_plus_one_sql_query_regression() {
    let base_a = spawn_test_server(|_req| async move {
        Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/json")
            .header("x-fw-sql-queries", "3")
            .body(Full::new(Bytes::from_static(
                br#"{"request_id":"a","total_cents":4500}"#,
            )))
            .unwrap()
    })
    .await;

    let base_b = spawn_test_server(|_req| async move {
        Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/json")
            .header("x-fw-sql-queries", "3")
            .body(Full::new(Bytes::from_static(
                br#"{"request_id":"b","total_cents":4500}"#,
            )))
            .unwrap()
    })
    .await;

    // Candidate returns identical business payload, but introduces an N+1 loop (3 -> 28 queries)
    let candidate = spawn_test_server(|_req| async move {
        Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/json")
            .header("x-fw-sql-queries", "28")
            .body(Full::new(Bytes::from_static(
                br#"{"request_id":"c","total_cents":4500}"#,
            )))
            .unwrap()
    })
    .await;

    let corpus = sample_checkout_corpus();
    let policy = ReplayPolicyConfig::default();

    let report = run_trifork_proof_live(
        &corpus,
        &base_a.origin(),
        &base_b.origin(),
        &candidate.origin(),
        &policy,
        None,
    )
    .await
    .expect("run live trifork proof");

    assert!(!report.passed);
    assert_eq!(report.base_sql_queries, 3);
    assert_eq!(report.candidate_sql_queries, 28);
    assert_eq!(report.breaking_deltas, 1);
    assert_eq!(
        report.deltas[0].kind,
        BehavioralDiffKind::SqlQueryRegression
    );
    assert!(report.deltas[0].is_breaking);
}

#[test]
fn pure_trifork_evaluates_type_changes_plain_text_5xx_and_db_lock_proof() {
    let corpus = sample_checkout_corpus();
    let policy = ReplayPolicyConfig::default();

    let msg_a = HttpMessage {
        status: Some(200),
        body_utf8: "plain-deterministic-v1".to_string(),
        ..Default::default()
    };
    let msg_b = msg_a.clone();
    let msg_cand = HttpMessage {
        status: Some(502),
        body_utf8: "plain-broken-v2".to_string(),
        ..Default::default()
    };

    let report = evaluate_trifork_responses(
        &corpus,
        std::slice::from_ref(&msg_a),
        std::slice::from_ref(&msg_b),
        std::slice::from_ref(&msg_cand),
        &[Some(2)],
        &[Some(2)],
        &policy,
        None,
    );
    assert!(!report.passed);
    assert_eq!(report.base_5xx_count, 0);
    assert_eq!(report.candidate_5xx_count, 1);
    assert!(report
        .deltas
        .iter()
        .any(|d| d.kind == BehavioralDiffKind::StatusChanged && d.is_breaking));
    assert!(report
        .deltas
        .iter()
        .any(|d| d.kind == BehavioralDiffKind::BodyTextChanged && d.is_breaking));

    // JSON type change check (number -> string)
    let json_num = HttpMessage {
        status: Some(200),
        body_utf8: r#"{"count":10}"#.to_string(),
        ..Default::default()
    };
    let json_str = HttpMessage {
        status: Some(200),
        body_utf8: r#"{"count":"ten"}"#.to_string(),
        ..Default::default()
    };
    let type_report = evaluate_trifork_responses(
        &corpus,
        std::slice::from_ref(&json_num),
        std::slice::from_ref(&json_num),
        std::slice::from_ref(&json_str),
        &[None],
        &[None],
        &policy,
        None,
    );
    assert!(!type_report.passed);
    assert_eq!(type_report.deltas.len(), 1);
    assert_eq!(
        type_report.deltas[0].kind,
        BehavioralDiffKind::JsonTypeChanged
    );
    assert_eq!(type_report.deltas[0].json_path, "$.count");
    assert!(type_report.deltas[0].is_breaking);

    // Identical responses still fail overall proof if DbLockProof failed
    let failed_lock = DbLockProof {
        migration_files_applied: 1,
        max_access_exclusive_ms: 950,
        max_allowed_lock_ms: 250,
        blocked_queries_observed: 4,
        passed: false,
    };
    let lock_report = evaluate_trifork_responses(
        &corpus,
        std::slice::from_ref(&msg_a),
        std::slice::from_ref(&msg_b),
        std::slice::from_ref(&msg_a),
        &[Some(2)],
        &[Some(2)],
        &policy,
        Some(failed_lock),
    );
    assert_eq!(lock_report.breaking_deltas, 0);
    assert_eq!(lock_report.identical_count, 1);
    assert!(!lock_report.passed);
}
