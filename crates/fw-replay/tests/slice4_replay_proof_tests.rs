use std::collections::BTreeMap;
use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use fw_protocol::{
    sha256_hex, BehavioralDiffKind, HttpMessage, OutboundCall, RecordedExchange, ReplayCorpus,
    ReplayPolicyConfig,
};
use fw_replay::{
    render_measured_proof_markdown, replay_corpus_repeatedly, run_trifork_proof_measured,
    start_egress_stub_server, start_recording_proxy, ReplayError,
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

async fn raw_http1_call_with_host(
    addr: SocketAddr,
    host_override: Option<&str>,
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
        let host_value = host_override
            .map(ToString::to_string)
            .unwrap_or_else(|| addr.to_string());
        hdrs.insert(
            HOST,
            HeaderValue::from_str(&host_value).expect("host header"),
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

#[tokio::test]
async fn record_three_requests_then_replay_five_times_proving_determinism() {
    let replay_header_hits = Arc::new(AtomicUsize::new(0));
    let fixed_clock_hits = Arc::new(AtomicUsize::new(0));
    let replay_hits_clone = Arc::clone(&replay_header_hits);
    let clock_hits_clone = Arc::clone(&fixed_clock_hits);

    let origin = spawn_test_server(move |req| {
        let replay_hits = Arc::clone(&replay_hits_clone);
        let clock_hits = Arc::clone(&clock_hits_clone);
        async move {
            let method = req.method().as_str().to_string();
            let path = req
                .uri()
                .path_and_query()
                .map(|pq| pq.as_str().to_string())
                .unwrap_or_else(|| "/".to_string());

            let is_replay = req
                .headers()
                .get("x-forgeway-replay")
                .and_then(|v| v.to_str().ok())
                == Some("1");
            if is_replay {
                replay_hits.fetch_add(1, Ordering::Relaxed);
            }

            let fixed_clock = req
                .headers()
                .get("x-forgeway-fixed-clock")
                .and_then(|v| v.to_str().ok())
                .map(ToString::to_string);
            if fixed_clock.as_deref() == Some("2026-12-04T12:00:00Z") {
                clock_hits.fetch_add(1, Ordering::Relaxed);
            }

            let body_bytes = req
                .into_body()
                .collect()
                .await
                .expect("read body")
                .to_bytes();
            let body_str = String::from_utf8_lossy(&body_bytes).into_owned();

            let (status, payload) = match (method.as_str(), path.as_str()) {
                ("GET", "/v1/health") => (
                    StatusCode::OK,
                    serde_json::json!({
                        "status": "ok",
                        "clock": fixed_clock.unwrap_or_else(|| "live".to_string()),
                    })
                    .to_string(),
                ),
                ("POST", "/v1/quotes") => (
                    StatusCode::CREATED,
                    serde_json::json!({
                        "accepted": true,
                        "input": body_str,
                        "total_cents": 4200,
                    })
                    .to_string(),
                ),
                ("GET", "/v1/items?limit=2") => (
                    StatusCode::OK,
                    serde_json::json!({
                        "items": ["alpha", "beta"],
                        "count": 2,
                    })
                    .to_string(),
                ),
                _ => (
                    StatusCode::NOT_FOUND,
                    r#"{"error":"not_found"}"#.to_string(),
                ),
            };

            Response::builder()
                .status(status)
                .header(CONTENT_TYPE, "application/json")
                .body(Full::new(Bytes::from(payload)))
                .expect("build response")
        }
    })
    .await;

    let proxy = start_recording_proxy(
        "127.0.0.1:0".parse().expect("bind addr"),
        origin.origin(),
        true,
    )
    .await
    .expect("start recording proxy");

    // Send 3 live requests through the recording proxy
    let (s1, _, _) =
        raw_http1_call_with_host(proxy.local_addr, None, Method::GET, "/v1/health", &[], "").await;
    assert_eq!(s1, 200);

    let (s2, _, _) = raw_http1_call_with_host(
        proxy.local_addr,
        None,
        Method::POST,
        "/v1/quotes",
        &[("content-type", "application/json")],
        r#"{"sku":"starter","qty":2}"#,
    )
    .await;
    assert_eq!(s2, 201);

    let (s3, _, _) = raw_http1_call_with_host(
        proxy.local_addr,
        None,
        Method::GET,
        "/v1/items?limit=2",
        &[],
        "",
    )
    .await;
    assert_eq!(s3, 200);

    let corpus = proxy.snapshot_corpus("slice4-recorded-session");
    assert_eq!(corpus.exchanges.len(), 3);
    proxy.shutdown();

    let repeat_report =
        replay_corpus_repeatedly(&corpus, &origin.origin(), 5, Some("2026-12-04T12:00:00Z"))
            .await
            .expect("repeat replay");

    assert_eq!(repeat_report.runs, 5);
    assert_eq!(repeat_report.exchanges_per_run, 3);
    assert_eq!(repeat_report.identical_runs, 5);
    assert!(repeat_report.all_identical);
    assert!(repeat_report.mismatches.is_empty());
    assert!(repeat_report.p50_ms <= repeat_report.p95_ms);
    assert_eq!(replay_header_hits.load(Ordering::Relaxed), 15);
    assert_eq!(fixed_clock_hits.load(Ordering::Relaxed), 15);
}

#[tokio::test]
async fn repeat_replay_detects_non_deterministic_run_drift() {
    let counter = Arc::new(AtomicUsize::new(0));
    let counter_clone = Arc::clone(&counter);

    let flaky_origin = spawn_test_server(move |_req| {
        let n = counter_clone.fetch_add(1, Ordering::Relaxed) + 1;
        async move {
            // Run 3 diverges from the baseline response
            let body = if n == 3 {
                r#"{"value":"drifted"}"#
            } else {
                r#"{"value":"stable"}"#
            };
            Response::builder()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, "application/json")
                .body(Full::new(Bytes::from(body)))
                .unwrap()
        }
    })
    .await;

    let corpus = ReplayCorpus {
        corpus_id: "flaky-check".to_string(),
        created_at_utc: "2026-12-04T12:00:00Z".to_string(),
        pii_scrubbed: true,
        exchanges: vec![RecordedExchange {
            exchange_id: "ex-000001".to_string(),
            recorded_at_utc: "2026-12-04T12:00:00Z".to_string(),
            inbound_request: HttpMessage {
                method: Some("GET".to_string()),
                path: Some("/v1/check".to_string()),
                status: None,
                headers: BTreeMap::new(),
                body_utf8: String::new(),
            },
            recorded_response: HttpMessage::default(),
            outbound_calls: Vec::new(),
            sql_query_count: None,
        }],
    };

    let report = replay_corpus_repeatedly(&corpus, &flaky_origin.origin(), 5, None)
        .await
        .expect("repeat replay");

    assert_eq!(report.runs, 5);
    assert_eq!(report.identical_runs, 4);
    assert!(!report.all_identical);
    assert_eq!(report.mismatches.len(), 1);
    assert!(report.mismatches[0].contains("run 3"));
}

#[tokio::test]
async fn trifork_measured_proof_captures_latency_delta_json_diff_and_renders_markdown() {
    let seq_a = Arc::new(AtomicU64::new(1));
    let base_a = spawn_test_server(move |_req| {
        let n = seq_a.fetch_add(1, Ordering::Relaxed);
        async move {
            let body = serde_json::json!({
                "request_id": format!("req-a-{n}"),
                "price_cents": 2500,
                "currency": "USD"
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

    let seq_b = Arc::new(AtomicU64::new(100));
    let base_b = spawn_test_server(move |_req| {
        let n = seq_b.fetch_add(1, Ordering::Relaxed);
        async move {
            let body = serde_json::json!({
                "request_id": format!("req-b-{n}"),
                "price_cents": 2500,
                "currency": "USD"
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

    // Candidate adds ~35ms latency per request and mutates `price_cents` from 2500 -> 2750
    let candidate = spawn_test_server(|_req| async move {
        tokio::time::sleep(Duration::from_millis(35)).await;
        let body = serde_json::json!({
            "request_id": "req-cand-999",
            "price_cents": 2750,
            "currency": "USD"
        })
        .to_string();
        Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/json")
            .header("x-fw-sql-queries", "4")
            .body(Full::new(Bytes::from(body)))
            .unwrap()
    })
    .await;

    let corpus = ReplayCorpus {
        corpus_id: "measured-pricing-corpus".to_string(),
        created_at_utc: "2026-12-04T12:00:00Z".to_string(),
        pii_scrubbed: true,
        exchanges: (1..=3)
            .map(|i| RecordedExchange {
                exchange_id: format!("ex-{i:06}"),
                recorded_at_utc: "2026-12-04T12:00:00Z".to_string(),
                inbound_request: HttpMessage {
                    method: Some("GET".to_string()),
                    path: Some(format!("/api/v1/price?sku={i}")),
                    status: None,
                    headers: BTreeMap::new(),
                    body_utf8: String::new(),
                },
                recorded_response: HttpMessage::default(),
                outbound_calls: Vec::new(),
                sql_query_count: Some(3),
            })
            .collect(),
    };

    let policy = ReplayPolicyConfig::default();
    let measured = run_trifork_proof_measured(
        &corpus,
        &base_a.origin(),
        &base_b.origin(),
        &candidate.origin(),
        &policy,
    )
    .await
    .expect("run measured trifork proof");

    assert!(!measured.report.passed);
    assert_eq!(measured.report.total_exchanges, 3);
    assert_eq!(measured.report.identical_count, 0);
    assert_eq!(measured.report.breaking_deltas, 3);
    assert_eq!(
        measured.report.auto_masked_noise_paths,
        vec!["$.request_id".to_string()]
    );
    assert!(measured.report.deltas.iter().all(|d| {
        d.kind == BehavioralDiffKind::JsonValueChanged
            && d.json_path == "$.price_cents"
            && d.base_summary == "2500"
            && d.candidate_summary == "2750"
            && d.is_breaking
    }));
    assert_eq!(measured.report.base_sql_queries, 9);
    assert_eq!(measured.report.candidate_sql_queries, 12);

    assert!(
        measured.candidate_p50_ms >= 25,
        "expected candidate p50 >= 25ms, got {}ms",
        measured.candidate_p50_ms
    );
    assert!(
        measured.base_p50_ms < measured.candidate_p50_ms,
        "expected base p50 ({}ms) < candidate p50 ({}ms)",
        measured.base_p50_ms,
        measured.candidate_p50_ms
    );
    assert_eq!(
        measured.latency_delta_ms,
        measured.candidate_p50_ms as i64 - measured.base_p50_ms as i64
    );
    assert!(measured.latency_delta_ms > 0);
    assert!((measured.base_error_rate_pct - 0.0).abs() < f64::EPSILON);
    assert!((measured.candidate_error_rate_pct - 0.0).abs() < f64::EPSILON);

    let md = render_measured_proof_markdown(&measured, "acme/checkout", Some(42));
    assert!(md.contains("`acme/checkout` (#42)"));
    assert!(md.contains("**Verdict:** FAIL"));
    assert!(md.contains("| Responses changed | 0 / 3 | 3 / 3 | +3 |"));
    assert!(md.contains("| Breaking deltas | 0 | 3 | +3 |"));
    assert!(md.contains(&format!(
        "| p50 latency | {} ms | {} ms | +{} ms |",
        measured.base_p50_ms, measured.candidate_p50_ms, measured.latency_delta_ms
    )));
    assert!(md.contains("| 5xx count | 0 (0.0%) | 0 (0.0%) | 0 |"));
    assert!(md.contains("| SQL query count | 9 | 12 | +3 |"));
    assert!(md.contains("`$.request_id`"));
    assert!(md.contains("`$.price_cents`"));
}

#[tokio::test]
async fn egress_stub_server_matches_by_target_origin_host_without_path_collision() {
    let empty_sha = sha256_hex(b"");
    let json_hdrs = BTreeMap::from([("content-type".to_string(), "application/json".to_string())]);

    let stubs = vec![
        OutboundCall {
            target_origin: "https://api.stripe.com".to_string(),
            method: "GET".to_string(),
            path_and_query: "/v1/status".to_string(),
            request_body_sha256: empty_sha.clone(),
            status: 200,
            response_headers: json_hdrs.clone(),
            response_body_utf8: r#"{"provider":"stripe","healthy":true}"#.to_string(),
        },
        OutboundCall {
            target_origin: "https://api.github.com".to_string(),
            method: "GET".to_string(),
            path_and_query: "/v1/status".to_string(),
            request_body_sha256: empty_sha.clone(),
            status: 200,
            response_headers: json_hdrs.clone(),
            response_body_utf8: r#"{"provider":"github","healthy":true}"#.to_string(),
        },
        OutboundCall {
            target_origin: String::new(),
            method: "GET".to_string(),
            path_and_query: "/v1/fallback".to_string(),
            request_body_sha256: empty_sha,
            status: 200,
            response_headers: json_hdrs,
            response_body_utf8: r#"{"provider":"host-agnostic"}"#.to_string(),
        },
    ];

    let stub_handle = start_egress_stub_server("127.0.0.1:0".parse().unwrap(), stubs)
        .await
        .expect("start egress stub server");

    // 1. Host: api.stripe.com -> Stripe stub
    let (st1, _, b1) = raw_http1_call_with_host(
        stub_handle.local_addr,
        Some("api.stripe.com"),
        Method::GET,
        "/v1/status",
        &[],
        "",
    )
    .await;
    assert_eq!(st1, 200);
    assert_eq!(b1, r#"{"provider":"stripe","healthy":true}"#);

    // 2. Host: api.github.com -> GitHub stub (same `/v1/status` path, zero collision!)
    let (st2, _, b2) = raw_http1_call_with_host(
        stub_handle.local_addr,
        Some("api.github.com"),
        Method::GET,
        "/v1/status",
        &[],
        "",
    )
    .await;
    assert_eq!(st2, 200);
    assert_eq!(b2, r#"{"provider":"github","healthy":true}"#);

    // 3. Default HTTPS port (:443) in Host header normalizes to the same origin
    let (st3, _, b3) = raw_http1_call_with_host(
        stub_handle.local_addr,
        Some("api.stripe.com:443"),
        Method::GET,
        "/v1/status",
        &[],
        "",
    )
    .await;
    assert_eq!(st3, 200);
    assert_eq!(b3, r#"{"provider":"stripe","healthy":true}"#);

    // 4. Explicit x-forgeway-target-origin header routes cleanly even with loopback Host
    let (st4, _, b4) = raw_http1_call_with_host(
        stub_handle.local_addr,
        None,
        Method::GET,
        "/v1/status",
        &[("x-forgeway-target-origin", "https://api.github.com")],
        "",
    )
    .await;
    assert_eq!(st4, 200);
    assert_eq!(b4, r#"{"provider":"github","healthy":true}"#);

    // 5. Unrecorded Host sharing `/v1/status` is sealed with HTTP 599 instead of colliding
    let (st5, _, b5) = raw_http1_call_with_host(
        stub_handle.local_addr,
        Some("api.unrecorded.example"),
        Method::GET,
        "/v1/status",
        &[],
        "",
    )
    .await;
    assert_eq!(st5, 599);
    assert_eq!(
        b5,
        r#"{"error":"forgeway_network_sealed_unrecorded_egress"}"#
    );

    // 6. Empty `target_origin` stub acts as host-agnostic fallback
    let (st6, _, b6) = raw_http1_call_with_host(
        stub_handle.local_addr,
        Some("any.external.service"),
        Method::GET,
        "/v1/fallback",
        &[],
        "",
    )
    .await;
    assert_eq!(st6, 200);
    assert_eq!(b6, r#"{"provider":"host-agnostic"}"#);

    assert_eq!(stub_handle.matched_calls(), 5);
    assert_eq!(stub_handle.unmatched_blocked_calls(), 1);

    stub_handle.shutdown();
}

#[tokio::test]
async fn repeat_replay_normalizes_json_key_ordering_and_rejects_zero_runs() {
    let call_num = Arc::new(AtomicUsize::new(0));
    let call_num_clone = Arc::clone(&call_num);

    let origin = spawn_test_server(move |_req| {
        let n = call_num_clone.fetch_add(1, Ordering::Relaxed);
        async move {
            // Alternate JSON object key ordering across runs
            let body = if n.is_multiple_of(2) {
                r#"{"b":2,"a":1,"nested":{"z":true,"y":false}}"#
            } else {
                r#"{"nested":{"y":false,"z":true},"a":1,"b":2}"#
            };
            Response::builder()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, "application/json")
                .body(Full::new(Bytes::from(body)))
                .unwrap()
        }
    })
    .await;

    let corpus = ReplayCorpus {
        corpus_id: "key-order-corpus".to_string(),
        created_at_utc: "2026-12-04T12:00:00Z".to_string(),
        pii_scrubbed: true,
        exchanges: vec![RecordedExchange {
            exchange_id: "ex-000001".to_string(),
            recorded_at_utc: "2026-12-04T12:00:00Z".to_string(),
            inbound_request: HttpMessage {
                method: Some("GET".to_string()),
                path: Some("/v1/canonical".to_string()),
                status: None,
                headers: BTreeMap::new(),
                body_utf8: String::new(),
            },
            recorded_response: HttpMessage::default(),
            outbound_calls: Vec::new(),
            sql_query_count: None,
        }],
    };

    let err = replay_corpus_repeatedly(&corpus, &origin.origin(), 0, None)
        .await
        .expect_err("runs=0 must error");
    assert!(matches!(err, ReplayError::InvalidInput(_)));

    let report = replay_corpus_repeatedly(&corpus, &origin.origin(), 4, None)
        .await
        .expect("repeat replay");
    assert!(report.all_identical);
    assert_eq!(report.identical_runs, 4);
    assert!(report.mismatches.is_empty());
}

#[tokio::test]
async fn trifork_measured_proof_computes_5xx_error_rate_and_passing_markdown() {
    let base_a = spawn_test_server(|_req| async move {
        Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/json")
            .header("x-fw-sql-queries", "2")
            .body(Full::new(Bytes::from_static(br#"{"ok":true}"#)))
            .unwrap()
    })
    .await;

    let base_b = spawn_test_server(|_req| async move {
        Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/json")
            .header("x-fw-sql-queries", "2")
            .body(Full::new(Bytes::from_static(br#"{"ok":true}"#)))
            .unwrap()
    })
    .await;

    let candidate_ok = spawn_test_server(|_req| async move {
        Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/json")
            .header("x-fw-sql-queries", "2")
            .body(Full::new(Bytes::from_static(br#"{"ok":true}"#)))
            .unwrap()
    })
    .await;

    let candidate_half_500 = spawn_test_server(|req| async move {
        let fail = req.uri().path() == "/fail";
        Response::builder()
            .status(if fail {
                StatusCode::INTERNAL_SERVER_ERROR
            } else {
                StatusCode::OK
            })
            .header(CONTENT_TYPE, "application/json")
            .header("x-fw-sql-queries", "2")
            .body(Full::new(Bytes::from_static(br#"{"ok":true}"#)))
            .unwrap()
    })
    .await;

    let corpus = ReplayCorpus {
        corpus_id: "error-rate-corpus".to_string(),
        created_at_utc: "2026-12-04T12:00:00Z".to_string(),
        pii_scrubbed: true,
        exchanges: vec![
            RecordedExchange {
                exchange_id: "ex-000001".to_string(),
                recorded_at_utc: "2026-12-04T12:00:00Z".to_string(),
                inbound_request: HttpMessage {
                    method: Some("GET".to_string()),
                    path: Some("/ok".to_string()),
                    status: None,
                    headers: BTreeMap::new(),
                    body_utf8: String::new(),
                },
                recorded_response: HttpMessage::default(),
                outbound_calls: Vec::new(),
                sql_query_count: Some(2),
            },
            RecordedExchange {
                exchange_id: "ex-000002".to_string(),
                recorded_at_utc: "2026-12-04T12:00:00Z".to_string(),
                inbound_request: HttpMessage {
                    method: Some("GET".to_string()),
                    path: Some("/fail".to_string()),
                    status: None,
                    headers: BTreeMap::new(),
                    body_utf8: String::new(),
                },
                recorded_response: HttpMessage::default(),
                outbound_calls: Vec::new(),
                sql_query_count: Some(2),
            },
        ],
    };

    let policy = ReplayPolicyConfig::default();

    let passing = run_trifork_proof_measured(
        &corpus,
        &base_a.origin(),
        &base_b.origin(),
        &candidate_ok.origin(),
        &policy,
    )
    .await
    .expect("passing measured proof");
    assert!(passing.report.passed);
    let pass_md = render_measured_proof_markdown(&passing, "acme/api", None);
    assert!(pass_md.contains("### Forgeway Tri-Fork Proof: `acme/api`"));
    assert!(!pass_md.contains("(#"));
    assert!(pass_md.contains("**Verdict:** PASS"));

    let failing = run_trifork_proof_measured(
        &corpus,
        &base_a.origin(),
        &base_b.origin(),
        &candidate_half_500.origin(),
        &policy,
    )
    .await
    .expect("failing measured proof");
    assert!(!failing.report.passed);
    assert!((failing.base_error_rate_pct - 0.0).abs() < f64::EPSILON);
    assert!((failing.candidate_error_rate_pct - 50.0).abs() < f64::EPSILON);
    let fail_md = render_measured_proof_markdown(&failing, "acme/api", Some(7));
    assert!(fail_md.contains("| 5xx count | 0 (0.0%) | 1 (50.0%) | +1 |"));
    assert!(fail_md.contains("**Verdict:** FAIL"));
}
