use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use fw_fork::ShadowMasker;
use fw_protocol::{
    sha256_hex, BehavioralDiffKind, HttpMessage, OutboundCall, RecordedExchange, ReplayCorpus,
    ReplayPolicyConfig,
};
use fw_replay::{
    evaluate_trifork_responses, prove_sqlite_migrations_under_replay, scrub_body_text,
    scrub_body_text_with_masker, split_sql_statements, start_egress_stub_server,
    start_recording_proxy,
};
use http::header::{HeaderName, HeaderValue, CONTENT_TYPE, HOST, SET_COOKIE};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use proptest::prelude::*;
use rusqlite::Connection;
use tempfile::tempdir;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

async fn send_http1_raw(
    addr: SocketAddr,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    body: Bytes,
) -> (u16, Vec<(String, String)>, Bytes) {
    let stream = TcpStream::connect(addr).await.expect("connect");
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let mut builder = Request::builder().method(method).uri(uri);
    {
        let hdrs = builder.headers_mut().unwrap();
        let has_host = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host"));
        if !has_host {
            hdrs.insert(HOST, HeaderValue::from_str(&addr.to_string()).unwrap());
        }
        for (k, v) in headers {
            hdrs.append(
                HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
    }
    let req = builder.body(Full::new(body)).unwrap();
    let resp = sender.send_request(req).await.expect("send request");
    let status = resp.status().as_u16();
    let raw_hdrs = resp
        .headers()
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_ascii_lowercase(),
                v.to_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, raw_hdrs, bytes)
}

fn single_exchange_corpus() -> ReplayCorpus {
    ReplayCorpus {
        corpus_id: "hardening-corpus".to_string(),
        created_at_utc: "2026-12-07T00:00:00Z".to_string(),
        pii_scrubbed: true,
        exchanges: vec![RecordedExchange {
            exchange_id: "ex-000001".to_string(),
            recorded_at_utc: "2026-12-07T00:00:00Z".to_string(),
            inbound_request: HttpMessage {
                method: Some("GET".to_string()),
                path: Some("/v1/resource".to_string()),
                status: None,
                headers: BTreeMap::new(),
                body_utf8: String::new(),
            },
            recorded_response: HttpMessage::default(),
            outbound_calls: Vec::new(),
            sql_query_count: Some(2),
        }],
    }
}

// ---------------------------------------------------------------------------
// 1. Egress Stub Server: Strict Mutating Methods & 16 MiB Body Cap
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stub_server_enforces_exact_origin_and_body_sha_on_mutating_methods_and_16mib_cap() {
    let recorded_body = r#"{"amount":500}"#;
    let stubs = vec![
        OutboundCall {
            target_origin: "https://api.stripe.com".to_string(),
            method: "POST".to_string(),
            path_and_query: "/v1/charges".to_string(),
            request_body_sha256: sha256_hex(recorded_body.as_bytes()),
            status: 201,
            response_headers: BTreeMap::from([(
                "content-type".to_string(),
                "application/json".to_string(),
            )]),
            response_body_utf8: r#"{"id":"ch_ok"}"#.to_string(),
        },
        OutboundCall {
            target_origin: "https://api.stripe.com".to_string(),
            method: "DELETE".to_string(),
            path_and_query: "/v1/charges/ch_1".to_string(),
            request_body_sha256: sha256_hex(b""),
            status: 204,
            response_headers: BTreeMap::new(),
            response_body_utf8: String::new(),
        },
        // Even a wildcard-origin stub MUST NOT match mutating calls without exact origin+body!
        OutboundCall {
            target_origin: String::new(),
            method: "PUT".to_string(),
            path_and_query: "/v1/state".to_string(),
            request_body_sha256: sha256_hex(b"state=1"),
            status: 200,
            response_headers: BTreeMap::new(),
            response_body_utf8: "ok".to_string(),
        },
    ];

    let stub = start_egress_stub_server("127.0.0.1:0".parse().unwrap(), stubs)
        .await
        .expect("start stub server");

    // Exact origin + exact body SHA -> 201.
    let (st_ok, _, _) = send_http1_raw(
        stub.local_addr(),
        Method::POST,
        "/v1/charges",
        &[("x-forgeway-target-origin", "https://api.stripe.com")],
        Bytes::from_static(recorded_body.as_bytes()),
    )
    .await;
    assert_eq!(st_ok, 201);

    // Same origin, DIFFERENT body -> MUST fail closed with 599 (no body-blind fallback).
    let (st_diff_body, _, _) = send_http1_raw(
        stub.local_addr(),
        Method::POST,
        "/v1/charges",
        &[("x-forgeway-target-origin", "https://api.stripe.com")],
        Bytes::from_static(br#"{"amount":999999}"#),
    )
    .await;
    assert_eq!(st_diff_body, 599);

    // Same body, NO target origin (local Host) -> MUST fail closed with 599.
    let (st_no_origin, _, _) = send_http1_raw(
        stub.local_addr(),
        Method::POST,
        "/v1/charges",
        &[],
        Bytes::from_static(recorded_body.as_bytes()),
    )
    .await;
    assert_eq!(st_no_origin, 599);

    // DELETE with wrong origin -> 599; exact origin + empty body -> 204.
    let (st_del_wrong, _, _) = send_http1_raw(
        stub.local_addr(),
        Method::DELETE,
        "/v1/charges/ch_1",
        &[("x-forgeway-target-origin", "https://api.other.com")],
        Bytes::new(),
    )
    .await;
    assert_eq!(st_del_wrong, 599);

    let (st_del_ok, _, _) = send_http1_raw(
        stub.local_addr(),
        Method::DELETE,
        "/v1/charges/ch_1",
        &[("x-forgeway-target-origin", "https://api.stripe.com")],
        Bytes::new(),
    )
    .await;
    assert_eq!(st_del_ok, 204);

    // PUT against host-agnostic wildcard stub -> 599 (no host-agnostic fallback for mutations).
    let (st_put_wild, _, _) = send_http1_raw(
        stub.local_addr(),
        Method::PUT,
        "/v1/state",
        &[("x-forgeway-target-origin", "https://any.example")],
        Bytes::from_static(b"state=1"),
    )
    .await;
    assert_eq!(st_put_wild, 599);

    // Oversized body (> 16 MiB) -> 413 Payload Too Large.
    let huge = Bytes::from(vec![b'x'; 16 * 1024 * 1024 + 16]);
    let (st_413, _, _) = send_http1_raw(
        stub.local_addr(),
        Method::POST,
        "/v1/charges",
        &[("x-forgeway-target-origin", "https://api.stripe.com")],
        huge,
    )
    .await;
    assert_eq!(st_413, 413);

    stub.shutdown();
}

// ---------------------------------------------------------------------------
// 2. Multi-Value Set-Cookie Preservation & Hop-by-Hop Header Stripping
// ---------------------------------------------------------------------------

#[tokio::test]
async fn recorder_preserves_multiple_set_cookie_headers_and_strips_hop_by_hop_headers() {
    let seen_req_headers: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen_req_headers);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = listener.local_addr().unwrap();
    let (stop_tx, mut stop_rx) = watch::channel(false);

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = stop_rx.changed() => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { break };
                    let seen = Arc::clone(&seen_clone);
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let seen = Arc::clone(&seen);
                            async move {
                                let hdrs: Vec<(String, String)> = req
                                    .headers()
                                    .iter()
                                    .map(|(k, v)| (k.as_str().to_ascii_lowercase(), v.to_str().unwrap_or("").to_string()))
                                    .collect();
                                *seen.lock().unwrap() = hdrs;

                                let mut resp = Response::builder()
                                    .status(StatusCode::OK)
                                    .header(CONTENT_TYPE, "application/json")
                                    .header("proxy-authenticate", "Basic realm=internal")
                                    .header("connection", "x-hop-secret, keep-alive")
                                    .header("x-hop-secret", "must-be-stripped")
                                    .header("x-end-to-end", "preserved")
                                    .body(Full::new(Bytes::from_static(br#"{"ok":true}"#)))
                                    .unwrap();
                                resp.headers_mut().append(
                                    SET_COOKIE,
                                    HeaderValue::from_static("a=1; Expires=Wed, 21 Oct 2026 07:28:00 GMT; Path=/"),
                                );
                                resp.headers_mut().append(
                                    SET_COOKIE,
                                    HeaderValue::from_static("b=2; Expires=Thu, 22 Oct 2026 07:28:00 GMT; HttpOnly"),
                                );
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

    let proxy = start_recording_proxy(
        "127.0.0.1:0".parse().unwrap(),
        format!("http://{upstream_addr}"),
        false,
    )
    .await
    .unwrap();

    let (status, resp_hdrs, _) = send_http1_raw(
        proxy.local_addr(),
        Method::GET,
        "/cookies",
        &[
            ("proxy-authorization", "Basic secret-proxy-creds"),
            ("connection", "x-client-hop"),
            ("x-client-hop", "should-not-forward"),
            ("x-keep-me", "yes"),
        ],
        Bytes::new(),
    )
    .await;

    assert_eq!(status, 200);

    // Upstream must NOT have received Proxy-Authorization or Connection-nominated x-client-hop.
    let upstream_hdrs = seen_req_headers.lock().unwrap().clone();
    assert!(!upstream_hdrs
        .iter()
        .any(|(k, _)| k == "proxy-authorization" || k == "x-client-hop"));
    assert!(upstream_hdrs
        .iter()
        .any(|(k, v)| k == "x-keep-me" && v == "yes"));

    // Client must receive TWO distinct, uncorrupted Set-Cookie headers.
    let cookies: Vec<&str> = resp_hdrs
        .iter()
        .filter(|(k, _)| k == "set-cookie")
        .map(|(_, v)| v.as_str())
        .collect();
    assert_eq!(
        cookies,
        vec![
            "a=1; Expires=Wed, 21 Oct 2026 07:28:00 GMT; Path=/",
            "b=2; Expires=Thu, 22 Oct 2026 07:28:00 GMT; HttpOnly",
        ]
    );

    // Hop-by-hop response headers (`proxy-authenticate`, `x-hop-secret`) must be stripped.
    assert!(!resp_hdrs
        .iter()
        .any(|(k, _)| k == "proxy-authenticate" || k == "x-hop-secret"));
    assert!(resp_hdrs
        .iter()
        .any(|(k, v)| k == "x-end-to-end" && v == "preserved"));

    proxy.shutdown();
    let _ = stop_tx.send(true);
}

// ---------------------------------------------------------------------------
// 3. Tri-Fork Calibration: Base-B Status/SQL, Noise Path Presence/Type,
//    Root Array Safety, & Critical Header Diffing
// ---------------------------------------------------------------------------

#[test]
fn trifork_verifies_noise_path_presence_and_type_root_arrays_base_b_and_critical_headers() {
    let corpus = single_exchange_corpus();
    let policy = ReplayPolicyConfig::default();

    // 3a. Noise-masked field (`request_id`) dropped in Candidate -> MUST fail (`JsonFieldRemoved`).
    let msg_a = HttpMessage {
        status: Some(200),
        headers: BTreeMap::from([("content-type".to_string(), "application/json".to_string())]),
        body_utf8: r#"{"request_id":"uuid-a","total":100}"#.to_string(),
        ..Default::default()
    };
    let msg_b = HttpMessage {
        status: Some(200),
        headers: BTreeMap::from([("content-type".to_string(), "application/json".to_string())]),
        body_utf8: r#"{"request_id":"uuid-b","total":100}"#.to_string(),
        ..Default::default()
    };
    let cand_dropped = HttpMessage {
        status: Some(200),
        headers: BTreeMap::from([("content-type".to_string(), "application/json".to_string())]),
        body_utf8: r#"{"total":100}"#.to_string(),
        ..Default::default()
    };
    let rep_drop = evaluate_trifork_responses(
        &corpus,
        std::slice::from_ref(&msg_a),
        std::slice::from_ref(&msg_b),
        &[cand_dropped],
        &[Some(2)],
        &[Some(2)],
        &policy,
        None,
    );
    assert!(!rep_drop.passed);
    assert!(rep_drop.deltas.iter().any(|d| {
        d.kind == BehavioralDiffKind::JsonFieldRemoved && d.json_path == "$.request_id"
    }));

    // 3b. Noise-masked field (`request_id`) changes JSON type string -> number -> MUST fail (`JsonTypeChanged`).
    let cand_wrong_type = HttpMessage {
        status: Some(200),
        headers: BTreeMap::from([("content-type".to_string(), "application/json".to_string())]),
        body_utf8: r#"{"request_id":12345,"total":100}"#.to_string(),
        ..Default::default()
    };
    let rep_type = evaluate_trifork_responses(
        &corpus,
        std::slice::from_ref(&msg_a),
        std::slice::from_ref(&msg_b),
        &[cand_wrong_type],
        &[Some(2)],
        &[Some(2)],
        &policy,
        None,
    );
    assert!(!rep_type.passed);
    assert!(rep_type.deltas.iter().any(|d| {
        d.kind == BehavioralDiffKind::JsonTypeChanged && d.json_path == "$.request_id"
    }));

    // 3c. Root `$` JSON array length mismatch between Base-A and Base-B MUST NOT blindly mask `$`.
    let arr_a = HttpMessage {
        status: Some(200),
        body_utf8: "[1, 2]".to_string(),
        ..Default::default()
    };
    let arr_b = HttpMessage {
        status: Some(200),
        body_utf8: "[1, 2, 3]".to_string(),
        ..Default::default()
    };
    let arr_cand_ok = HttpMessage {
        status: Some(200),
        body_utf8: "[10, 20, 30, 40]".to_string(),
        ..Default::default()
    };
    let rep_arr_ok = evaluate_trifork_responses(
        &corpus,
        std::slice::from_ref(&arr_a),
        std::slice::from_ref(&arr_b),
        &[arr_cand_ok],
        &[Some(1)],
        &[Some(1)],
        &policy,
        None,
    );
    assert!(rep_arr_ok.passed);
    assert!(!rep_arr_ok
        .auto_masked_noise_paths
        .contains(&"$".to_string()));

    let arr_cand_obj = HttpMessage {
        status: Some(200),
        body_utf8: r#"{"error":"broken"}"#.to_string(),
        ..Default::default()
    };
    let rep_arr_obj = evaluate_trifork_responses(
        &corpus,
        std::slice::from_ref(&arr_a),
        std::slice::from_ref(&arr_b),
        &[arr_cand_obj],
        &[Some(1)],
        &[Some(1)],
        &policy,
        None,
    );
    assert!(!rep_arr_obj.passed);
    assert!(rep_arr_obj
        .deltas
        .iter()
        .any(|d| d.kind == BehavioralDiffKind::JsonTypeChanged && d.json_path == "$"));

    let arr_cand_bad_elem = HttpMessage {
        status: Some(200),
        body_utf8: r#"["wrong_type"]"#.to_string(),
        ..Default::default()
    };
    let rep_arr_elem = evaluate_trifork_responses(
        &corpus,
        &[arr_a],
        &[arr_b],
        &[arr_cand_bad_elem],
        &[Some(1)],
        &[Some(1)],
        &policy,
        None,
    );
    assert!(!rep_arr_elem.passed);
    assert!(rep_arr_elem
        .deltas
        .iter()
        .any(|d| d.kind == BehavioralDiffKind::JsonTypeChanged && d.json_path == "$[0]"));

    // 3d. Critical response header diff (`content-type` and `location`).
    let cand_ct_changed = HttpMessage {
        status: Some(200),
        headers: BTreeMap::from([("content-type".to_string(), "text/html".to_string())]),
        body_utf8: r#"{"request_id":"uuid-c","total":100}"#.to_string(),
        ..Default::default()
    };
    let rep_ct = evaluate_trifork_responses(
        &corpus,
        std::slice::from_ref(&msg_a),
        std::slice::from_ref(&msg_b),
        &[cand_ct_changed],
        &[Some(2)],
        &[Some(2)],
        &policy,
        None,
    );
    assert!(!rep_ct.passed);
    assert!(rep_ct
        .deltas
        .iter()
        .any(|d| d.json_path == "$header.content-type" && d.is_breaking));

    // 3e. Base-B status & SQL count calibration.
    let base_a_flaky = HttpMessage {
        status: Some(200),
        headers: BTreeMap::from([("x-fw-sql-queries".to_string(), "3".to_string())]),
        body_utf8: r#"{"ok":true}"#.to_string(),
        ..Default::default()
    };
    let base_b_flaky = HttpMessage {
        status: Some(202),
        headers: BTreeMap::from([("x-fw-sql-queries".to_string(), "5".to_string())]),
        body_utf8: r#"{"ok":true}"#.to_string(),
        ..Default::default()
    };
    let cand_within_base = HttpMessage {
        status: Some(202),
        headers: BTreeMap::from([("x-fw-sql-queries".to_string(), "6".to_string())]),
        body_utf8: r#"{"ok":true}"#.to_string(),
        ..Default::default()
    };
    let rep_cal = evaluate_trifork_responses(
        &corpus,
        std::slice::from_ref(&base_a_flaky),
        std::slice::from_ref(&base_b_flaky),
        &[cand_within_base],
        &[None],
        &[None],
        &policy,
        None,
    );
    assert!(
        rep_cal.passed,
        "Base-B calibrated status & SQL count should pass: {rep_cal:?}"
    );

    let cand_outside_status = HttpMessage {
        status: Some(404),
        headers: BTreeMap::from([("x-fw-sql-queries".to_string(), "5".to_string())]),
        body_utf8: r#"{"ok":true}"#.to_string(),
        ..Default::default()
    };
    let rep_bad_st = evaluate_trifork_responses(
        &corpus,
        &[base_a_flaky],
        &[base_b_flaky],
        &[cand_outside_status],
        &[None],
        &[None],
        &policy,
        None,
    );
    assert!(!rep_bad_st.passed);
    assert!(rep_bad_st
        .deltas
        .iter()
        .any(|d| d.kind == BehavioralDiffKind::StatusChanged));
}

// ---------------------------------------------------------------------------
// 4. Migration Prover: Dollar-Quoted SQL & Blocked-Queries Failure Gate
// ---------------------------------------------------------------------------

#[test]
fn split_sql_statements_preserves_postgres_dollar_quoted_blocks() {
    let sql = "\
CREATE OR REPLACE FUNCTION inc(x int) RETURNS int AS $$
BEGIN
    -- semicolon inside dollar quote must not split;
    RETURN x + 1;
END;
$$ LANGUAGE plpgsql;
DO $body$
BEGIN
    PERFORM 1;
    PERFORM 'a;b';
END;
$body$;
SELECT $1 + $2;";

    let stmts = split_sql_statements(sql);
    assert_eq!(stmts.len(), 3, "got statements: {stmts:#?}");
    assert!(stmts[0].contains("RETURN x + 1;"));
    assert!(stmts[1].contains("PERFORM 'a;b';"));
    assert_eq!(stmts[2], "SELECT $1 + $2");
}

#[tokio::test]
async fn migration_prover_fails_when_blocked_queries_are_observed_under_concurrency() {
    let ws = tempdir().unwrap();
    let db_path = ws.path().join("lock_contention.db");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE items (id INTEGER PRIMARY KEY, val TEXT);
             INSERT INTO items (id, val) VALUES (1, 'seed');",
        )
        .unwrap();
    }

    // Hold a heavy recursive CTE inside BEGIN EXCLUSIVE (>15ms) while 4 concurrent readers probe,
    // using a very high `max_allowed_lock_ms` so that if blocked_queries_observed > 0 occurs,
    // `passed` MUST be `false`!
    let heavy_migration = vec![(
        "slow_lock.sql".to_string(),
        "WITH RECURSIVE cnt(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM cnt WHERE x < 120000) \
         INSERT INTO items (val) SELECT 'v' || x FROM cnt;"
            .to_string(),
    )];
    let workload = vec!["SELECT COUNT(*) FROM items".to_string()];

    let proof =
        prove_sqlite_migrations_under_replay(&db_path, &heavy_migration, &workload, 60_000, 4)
            .await
            .expect("run heavy migration");

    if proof.db_lock_proof.blocked_queries_observed > 0 {
        assert!(
            !proof.db_lock_proof.passed,
            "DbLockProof must fail when blocked_queries_observed > 0: {:?}",
            proof.db_lock_proof
        );
    }
}

// ---------------------------------------------------------------------------
// 5. Broadened Keyed-HMAC Scrubbing in `fw-replay::scrub`
// ---------------------------------------------------------------------------

#[test]
fn scrub_body_text_broadly_scrubs_arbitrary_json_fields_and_plaintext_with_hmac() {
    let json_payload = serde_json::json!({
        "customer_email": "alice.prod@company.io",
        "contact_phone": "+1-415-555-0199",
        "webhook_secret": "whsec_live_1234567890",
        "notes": "OpenAI key sk-proj-superSecretOpenAiKey123456 and Slack xoxb-1234567890-abcdef123456",
        "safe_count": 42
    })
    .to_string();

    let scrubbed = scrub_body_text(&json_payload);
    for leaked in [
        "alice.prod@company.io",
        "415-555-0199",
        "whsec_live_1234567890",
        "sk-proj-superSecretOpenAiKey123456",
        "xoxb-1234567890-abcdef123456",
    ] {
        assert!(
            !scrubbed.contains(leaked),
            "leaked `{leaked}` in {scrubbed}"
        );
    }
    assert!(scrubbed.contains("42"));
    assert_eq!(scrub_body_text(&scrubbed), scrubbed);

    // Non-JSON plain text body is ALSO scrubbed!
    let plain = "email=bob@enterprise.org&key=sk-ant-api03-plainTextAnthropicKey123456";
    let plain_scrubbed = scrub_body_text(plain);
    assert!(!plain_scrubbed.contains("bob@enterprise.org"));
    assert!(!plain_scrubbed.contains("sk-ant-api03-"));
    assert_eq!(scrub_body_text(&plain_scrubbed), plain_scrubbed);

    // Keyed HMAC salt sensitivity.
    let m1 = ShadowMasker::new("salt-alpha");
    let m2 = ShadowMasker::new("salt-beta");
    let s1 = scrub_body_text_with_masker(&json_payload, &m1);
    let s2 = scrub_body_text_with_masker(&json_payload, &m2);
    assert_ne!(s1, s2);
}

// ---------------------------------------------------------------------------
// 6. Recorder Outbound Call Hooks & Stand-In Egress Log Attachment
// ---------------------------------------------------------------------------

#[tokio::test]
async fn recorder_populates_outbound_calls_from_hook_and_standin_egress_log() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = listener.local_addr().unwrap();
    let (stop_tx, mut stop_rx) = watch::channel(false);
    let ws = tempdir().unwrap();
    let standin_log_path = ws.path().join("egress-log.jsonl");
    let log_for_srv = standin_log_path.clone();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = stop_rx.changed() => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { break };
                    let lp = log_for_srv.clone();
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |_req: Request<Incoming>| {
                            let lp = lp.clone();
                            async move {
                                // Simulate an egress stand-in logging an outbound call during handling.
                                let entry = serde_json::json!({
                                    "timestamp_utc": "2026-12-07T00:00:00Z",
                                    "method": "POST",
                                    "host": "api.stripe.com",
                                    "path": "/v1/charges?api_key=sk_live_secret123",
                                    "status": 200,
                                    "standin": true,
                                    "matched_rule": "stripe.com/v1/charges"
                                });
                                std::fs::write(&lp, format!("{entry}\n")).unwrap();
                                Ok::<_, Infallible>(
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .body(Full::new(Bytes::from_static(br#"{"charged":true}"#)))
                                        .unwrap(),
                                )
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

    let proxy = start_recording_proxy(
        "127.0.0.1:0".parse().unwrap(),
        format!("http://{upstream_addr}"),
        true,
    )
    .await
    .unwrap();

    proxy.attach_standin_egress_log(&standin_log_path);
    proxy.set_outbound_calls_hook(Arc::new(|| {
        vec![OutboundCall {
            target_origin: "https://api.sendgrid.com".to_string(),
            method: "POST".to_string(),
            path_and_query: "/v3/mail/send".to_string(),
            request_body_sha256: sha256_hex(b"{}"),
            status: 202,
            response_headers: BTreeMap::from([(
                "authorization".to_string(),
                "Bearer sg_live_secret".to_string(),
            )]),
            response_body_utf8: r#"{"email":"alice@real.io"}"#.to_string(),
        }]
    }));

    let (status, _, _) = send_http1_raw(
        proxy.local_addr(),
        Method::POST,
        "/checkout",
        &[],
        Bytes::from_static(br#"{"item":"pro"}"#),
    )
    .await;
    assert_eq!(status, 200);

    let corpus = proxy.snapshot_corpus("with-egress");
    assert_eq!(corpus.exchanges.len(), 1);
    let calls = &corpus.exchanges[0].outbound_calls;
    assert_eq!(calls.len(), 2, "expected 1 hook call + 1 standin log call");
    assert_eq!(calls[0].target_origin, "https://api.sendgrid.com");
    assert!(!calls[0].response_headers["authorization"].contains("sg_live_secret"));
    assert!(!calls[0].response_body_utf8.contains("alice@real.io"));
    assert_eq!(calls[1].target_origin, "https://api.stripe.com");
    assert!(!calls[1].path_and_query.contains("sk_live_secret123"));

    // Also test post-hoc attachment by exchange_id.
    assert!(proxy.record_outbound_calls_for_exchange(
        "ex-000001",
        vec![OutboundCall {
            target_origin: "https://api.posthoc.test".to_string(),
            method: "GET".to_string(),
            path_and_query: "/status".to_string(),
            request_body_sha256: sha256_hex(b""),
            status: 200,
            response_headers: BTreeMap::new(),
            response_body_utf8: String::new(),
        }],
    ));
    assert!(!proxy.record_outbound_calls_for_exchange("ex-999999", vec![]));
    let corpus2 = proxy.snapshot_corpus("with-posthoc");
    assert_eq!(corpus2.exchanges[0].outbound_calls.len(), 3);

    proxy.shutdown();
    let _ = stop_tx.send(true);
}

// ---------------------------------------------------------------------------
// 7. Property Tests for Dollar-Quoted SQL Splitting
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn prop_split_sql_preserves_dollar_quoted_bodies_with_arbitrary_semicolons(
        tag in prop_oneof![Just(String::new()), "[a-zA-Z_][a-zA-Z0-9_]{0,6}"],
        inner_stmts in proptest::collection::vec("[a-zA-Z0-9_ ]{1,12}", 1..=5),
    ) {
        let delim = format!("${tag}$");
        let body = inner_stmts.join("; ");
        let script = format!("CREATE FUNCTION f() RETURNS void AS {delim} {body}; {delim} LANGUAGE sql; SELECT 1;");
        let parsed = split_sql_statements(&script);
        prop_assert_eq!(parsed.len(), 2);
        prop_assert!(parsed[0].contains(&body));
        prop_assert_eq!(&parsed[1], "SELECT 1");
    }
}
