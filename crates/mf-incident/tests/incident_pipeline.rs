//! Unit and live HTTP/1.1 (`hyper` on `127.0.0.1:0`) integration tests for `mf-incident`.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use hmac::{Hmac, Mac};
use http::{Request, Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_fork::{ForkManager, IsolationManifest};
use mf_gate::{verify_receipt, ReceiptSigner};
use mf_incident::{
    parse_alert_webhook, reproduce_and_prove_incident, select_pre_incident_snapshot,
    verify_webhook_hmac, IncidentError, IncidentReproRequest, IncidentStore,
};
use mf_protocol::{
    AlertSource, ApprovalMode, GateAction, GoldenSnapshotEntry, HttpMessage, IncidentAlert,
    IncidentReproStatus, MakefastConfig, ProtocolError, RecordedExchange, ReplayCorpus, RiskLevel,
};
use sha2::Sha256;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

type HmacSha256 = Hmac<Sha256>;

fn compute_hmac_hex(secret: &[u8], body: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret).expect("valid HMAC key");
    mac.update(body);
    hex::encode(mac.finalize().into_bytes())
}

struct LiveTestServer {
    origin: String,
    shutdown_tx: Option<watch::Sender<bool>>,
    accept_task: Option<JoinHandle<()>>,
}

impl Drop for LiveTestServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(task) = self.accept_task.take() {
            task.abort();
        }
    }
}

async fn spawn_route_server<F>(handler: F) -> LiveTestServer
where
    F: Fn(&str, &str) -> (u16, String) + Send + Sync + 'static,
{
    let bind_addr: SocketAddr = "127.0.0.1:0".parse().expect("valid loopback addr");
    let listener = TcpListener::bind(bind_addr)
        .await
        .expect("bind ephemeral port");
    let local_addr = listener.local_addr().expect("local_addr");
    let handler = Arc::new(handler);
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    let accept_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { continue };
                    let _ = stream.set_nodelay(true);
                    let h = Arc::clone(&handler);
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let h = Arc::clone(&h);
                            async move {
                                let method = req.method().as_str().to_string();
                                let path = req
                                    .uri()
                                    .path_and_query()
                                    .map(|pq| pq.as_str().to_string())
                                    .unwrap_or_else(|| "/".to_string());
                                let (code, body_str) = h(&method, &path);
                                let status = StatusCode::from_u16(code).unwrap_or(StatusCode::OK);
                                let resp = Response::builder()
                                    .status(status)
                                    .header("content-type", "application/json")
                                    .header("x-mf-sql-queries", "2")
                                    .body(Full::new(Bytes::from(body_str)))
                                    .expect("valid response");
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

    LiveTestServer {
        origin: format!("http://{local_addr}"),
        shutdown_tx: Some(shutdown_tx),
        accept_task: Some(accept_task),
    }
}

fn sample_config() -> MakefastConfig {
    MakefastConfig::from_toml_str(
        r#"
[project]
name = "checkout-platform"

[approval]
mode = "auto"

[fork]
backend = "auto"
mask_pii = true
"#,
    )
    .expect("valid makefast.toml")
}

fn make_exchange(id: &str, method: &str, path: &str, body: &str) -> RecordedExchange {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".to_string(), "application/json".to_string());
    RecordedExchange {
        exchange_id: id.to_string(),
        recorded_at_utc: "2026-11-27T11:59:55Z".to_string(),
        inbound_request: HttpMessage {
            method: Some(method.to_string()),
            path: Some(path.to_string()),
            status: None,
            headers,
            body_utf8: body.to_string(),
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
    }
}

#[test]
fn verifies_webhook_hmac_constant_time_formats_and_rejects_tampering() {
    let secret = b"whsec_super_secret_signing_key_2026";
    let body = br#"{"event":{"event_type":"incident.triggered","data":{"id":"PD-1"}}}"#;
    let digest = compute_hmac_hex(secret, body);

    // PagerDuty v3 `v1=<hex>`, GitHub/Datadog `sha256=<hex>`, raw `<hex>`, and uppercase hex.
    assert!(verify_webhook_hmac(secret, &format!("v1={digest}"), body));
    assert!(verify_webhook_hmac(
        secret,
        &format!("sha256={digest}"),
        body
    ));
    assert!(verify_webhook_hmac(secret, &digest, body));
    assert!(verify_webhook_hmac(
        secret,
        &format!("V1={}", digest.to_ascii_uppercase()),
        body
    ));

    // PagerDuty key-rotation header with multiple comma-separated signatures.
    let rotated_header = format!("v1={}, v1={digest}", "00".repeat(32));
    assert!(verify_webhook_hmac(secret, &rotated_header, body));

    // Rejections: wrong secret, tampered body, wrong digest, malformed hex, empty inputs.
    assert!(!verify_webhook_hmac(
        b"wrong-secret",
        &format!("v1={digest}"),
        body
    ));
    assert!(!verify_webhook_hmac(
        secret,
        &format!("v1={digest}"),
        b"{\"tampered\":1}"
    ));
    assert!(!verify_webhook_hmac(
        secret,
        &format!("v1={}", "ff".repeat(32)),
        body
    ));
    assert!(!verify_webhook_hmac(secret, "v1=not-hex-at-all!", body));
    assert!(!verify_webhook_hmac(secret, "", body));
    assert!(!verify_webhook_hmac(b"", &format!("v1={digest}"), body));
}

#[test]
fn parses_pagerduty_datadog_otel_and_direct_alert_webhooks() {
    // 1. PagerDuty v3 auto-detect & hinted
    let pd_json = r#"{
        "event": {
            "event_type": "incident.triggered",
            "occurred_at": "2026-11-27T12:00:00Z",
            "data": {
                "id": "Q1234ABCD",
                "title": "Checkout 500 spike on /api/v1/checkout",
                "urgency": "high",
                "service": {
                    "id": "PSVC01",
                    "summary": "checkout-api"
                },
                "custom_details": {
                    "route": "/api/v1/checkout",
                    "error_rate_pct": 18.5
                }
            }
        }
    }"#;
    let pd = parse_alert_webhook(None, pd_json).expect("parse PagerDuty v3");
    assert_eq!(pd.source, AlertSource::PagerDuty);
    assert_eq!(pd.incident_id, "Q1234ABCD");
    assert_eq!(pd.service, "checkout-api");
    assert_eq!(pd.title, "Checkout 500 spike on /api/v1/checkout");
    assert_eq!(pd.triggered_at_utc, "2026-11-27T12:00:00Z");
    assert_eq!(pd.failing_route.as_deref(), Some("/api/v1/checkout"));
    assert_eq!(pd.error_rate_pct, Some(18.5));
    assert_eq!(
        pd.metadata.get("event_type").map(String::as_str),
        Some("incident.triggered")
    );

    // 2. Datadog Monitor Webhook auto-detect & hinted
    let dd_json = r#"{
        "alert_id": "dd-998877",
        "title": "[P1] High 5xx error rate on payments-api",
        "service": "payments-api",
        "last_updated": "2026-11-27T12:05:30Z",
        "tags": ["env:prod", "route:/v1/charge", "team:core-payments"]
    }"#;
    let dd = parse_alert_webhook(None, dd_json).expect("parse Datadog");
    assert_eq!(dd.source, AlertSource::Datadog);
    assert_eq!(dd.incident_id, "dd-998877");
    assert_eq!(dd.service, "payments-api");
    assert_eq!(dd.triggered_at_utc, "2026-11-27T12:05:30Z");
    assert_eq!(dd.failing_route.as_deref(), Some("/v1/charge"));
    assert_eq!(dd.metadata.get("tag.env").map(String::as_str), Some("prod"));

    // 3. OpenTelemetry Alert Envelope auto-detect & hinted
    let otel_json = r#"{
        "resource": { "service.name": "inventory-svc" },
        "incident_id": "otel-inc-77",
        "severity_text": "ERROR",
        "timestamp": "2026-11-27T12:10:00Z",
        "route": "/api/stock/reserve"
    }"#;
    let otel =
        parse_alert_webhook(Some(AlertSource::OpenTelemetry), otel_json).expect("parse OTel");
    assert_eq!(otel.source, AlertSource::OpenTelemetry);
    assert_eq!(otel.incident_id, "otel-inc-77");
    assert_eq!(otel.service, "inventory-svc");
    assert_eq!(otel.triggered_at_utc, "2026-11-27T12:10:00Z");
    assert_eq!(otel.failing_route.as_deref(), Some("/api/stock/reserve"));
    assert!(otel.title.contains("inventory-svc"));
    assert_eq!(
        otel.metadata.get("severity_text").map(String::as_str),
        Some("ERROR")
    );

    // 4. Direct IncidentAlert JSON
    let direct_json = r#"{
        "incident_id": "gen-001",
        "source": "generic",
        "service": "auth-edge",
        "title": "Edge 502 Bad Gateway",
        "triggered_at_utc": "2026-11-27T12:15:00Z",
        "failing_route": "/oauth/token",
        "error_rate_pct": 42.0
    }"#;
    let direct = parse_alert_webhook(None, direct_json).expect("parse direct IncidentAlert");
    assert_eq!(direct.source, AlertSource::Generic);
    assert_eq!(direct.incident_id, "gen-001");
    assert_eq!(direct.service, "auth-edge");

    // 5. Malformed payloads produce IncidentError convertible into ProtocolError
    let err = parse_alert_webhook(None, "{not-valid-json").expect_err("malformed json must fail");
    let proto_err: ProtocolError = err.into();
    assert!(matches!(proto_err, ProtocolError::Operation(_)));
}

#[test]
fn selects_pre_incident_snapshot_with_safety_margin_and_fallback() {
    let snaps = vec![
        GoldenSnapshotEntry {
            snapshot_id: "snap-10m-before".to_string(),
            created_at_utc: "2026-11-27T11:50:00Z".to_string(),
            path: "/snapshots/snap-10m".to_string(),
            commit_sha: "1111111".to_string(),
        },
        GoldenSnapshotEntry {
            snapshot_id: "snap-2m-before".to_string(),
            created_at_utc: "2026-11-27T11:58:00Z".to_string(),
            path: "/snapshots/snap-2m".to_string(),
            commit_sha: "2222222".to_string(),
        },
        GoldenSnapshotEntry {
            snapshot_id: "snap-30s-before-inside-margin".to_string(),
            created_at_utc: "2026-11-27T11:59:30Z".to_string(),
            path: "/snapshots/snap-30s".to_string(),
            commit_sha: "3333333".to_string(),
        },
        GoldenSnapshotEntry {
            snapshot_id: "snap-after-alert".to_string(),
            created_at_utc: "2026-11-27T12:01:00Z".to_string(),
            path: "/snapshots/snap-after".to_string(),
            commit_sha: "4444444".to_string(),
        },
    ];

    // With a 90s safety margin before 12:00:00Z (cutoff = 11:58:30Z), `snap-2m-before` wins
    // and `snap-30s-before-inside-margin` is skipped.
    let chosen = select_pre_incident_snapshot(&snaps, "2026-11-27T12:00:00Z", 90)
        .expect("valid timestamps")
        .expect("snapshot found");
    assert_eq!(chosen.snapshot_id, "snap-2m-before");

    // Timezone offset equivalence (`13:00:00+01:00` == `12:00:00Z`)
    let chosen_tz = select_pre_incident_snapshot(&snaps, "2026-11-27T13:00:00+01:00", 90)
        .expect("valid tz timestamp")
        .expect("snapshot found");
    assert_eq!(chosen_tz.snapshot_id, "snap-2m-before");

    // When all pre-incident snapshots sit inside a large safety margin (e.g. 900s = 15m),
    // falls back to the most recent snapshot strictly `<= triggered_at`.
    let fallback = select_pre_incident_snapshot(&snaps, "2026-11-27T12:00:00Z", 900)
        .expect("valid fallback")
        .expect("fallback snapshot");
    assert_eq!(fallback.snapshot_id, "snap-30s-before-inside-margin");

    // When all snapshots are newer than `triggered_at` or slice is empty -> Ok(None).
    assert!(
        select_pre_incident_snapshot(&snaps, "2026-11-27T11:00:00Z", 60)
            .expect("valid")
            .is_none()
    );
    assert!(
        select_pre_incident_snapshot(&[], "2026-11-27T12:00:00Z", 60)
            .expect("empty slice")
            .is_none()
    );

    // Invalid RFC3339 returns Err even on an empty slice.
    assert!(matches!(
        select_pre_incident_snapshot(&[], "not-rfc3339", 60),
        Err(IncidentError::InvalidTimestamp { .. })
    ));
}

#[test]
fn sqlite_wal_store_persists_snapshots_and_incidents() {
    let tmp = TempDir::new().expect("tempdir");
    let db_path = tmp.path().join("state").join("incidents.db");
    let store = IncidentStore::open(&db_path).expect("open WAL store");
    assert_eq!(store.journal_mode().expect("journal mode"), "wal");

    store
        .register_snapshot(&GoldenSnapshotEntry {
            snapshot_id: "snap-b".to_string(),
            created_at_utc: "2026-11-27T11:58:00Z".to_string(),
            path: "/tmp/snap-b".to_string(),
            commit_sha: "bbbb222".to_string(),
        })
        .expect("register snap-b");
    store
        .register_snapshot(&GoldenSnapshotEntry {
            snapshot_id: "snap-a".to_string(),
            created_at_utc: "2026-11-27T11:50:00Z".to_string(),
            path: "/tmp/snap-a".to_string(),
            commit_sha: "aaaa111".to_string(),
        })
        .expect("register snap-a");

    let snaps = store.list_snapshots().expect("list snapshots");
    assert_eq!(snaps.len(), 2);
    assert_eq!(snaps[0].snapshot_id, "snap-a");
    assert_eq!(snaps[1].snapshot_id, "snap-b");

    let mem_store = IncidentStore::open_in_memory().expect("in-memory store");
    assert!(mem_store.list_incidents(10).expect("empty").is_empty());
    assert_eq!(store.list_incidents(0).expect("zero limit").len(), 0);
}

#[tokio::test]
async fn reproduces_live_500_on_cow_fork_rejects_bad_fixes_and_proves_real_fix() {
    let tmp = TempDir::new().expect("tempdir");
    let state_dir = tmp.path().join("fork-state");
    let fork_target_root = tmp.path().join("forks");
    let golden_root = tmp.path().join("golden-snapshots");

    // Create two golden snapshots on disk:
    // - `snap-clean-pre` at 11:58:00Z (120s before alert; satisfies 60s safety margin)
    // - `snap-too-close` at 11:59:40Z (20s before alert; inside 60s safety margin)
    let snap_clean_dir = golden_root.join("snap-clean-pre");
    let snap_close_dir = golden_root.join("snap-too-close");
    std::fs::create_dir_all(&snap_clean_dir).expect("mkdir snap_clean_dir");
    std::fs::create_dir_all(&snap_close_dir).expect("mkdir snap_close_dir");

    let raw_fixture = "customer_email=alice.real@customer-domain.com\n\
                       STRIPE_KEY=sk_live_9876543210abcdefABCDEF\n\
                       cart_discount_bps=null\n";
    std::fs::write(snap_clean_dir.join("fixture.env"), raw_fixture).expect("write fixture");
    std::fs::write(snap_close_dir.join("fixture.env"), "corrupted=true\n").expect("write close");

    let fork_mgr = ForkManager::new(&state_dir).expect("init ForkManager");
    let store = IncidentStore::open(tmp.path().join("incidents.sqlite")).expect("open store");
    let signer =
        ReceiptSigner::from_seed_hex("11".repeat(32).as_str()).expect("deterministic Ed25519 key");
    let config = sample_config();

    store
        .register_snapshot(&GoldenSnapshotEntry {
            snapshot_id: "snap-clean-pre".to_string(),
            created_at_utc: "2026-11-27T11:58:00Z".to_string(),
            path: snap_clean_dir.to_string_lossy().into_owned(),
            commit_sha: "base000111".to_string(),
        })
        .expect("register clean snap");
    store
        .register_snapshot(&GoldenSnapshotEntry {
            snapshot_id: "snap-too-close".to_string(),
            created_at_utc: "2026-11-27T11:59:40Z".to_string(),
            path: snap_close_dir.to_string_lossy().into_owned(),
            commit_sha: "base000222".to_string(),
        })
        .expect("register close snap");

    // Corpus with 2 healthy exchanges + 2 crashing exchanges.
    let corpus = ReplayCorpus {
        corpus_id: "corp-inc-4242".to_string(),
        created_at_utc: "2026-11-27T12:00:00Z".to_string(),
        pii_scrubbed: true,
        exchanges: vec![
            make_exchange("ex-health", "GET", "/healthz", ""),
            make_exchange("ex-catalog", "GET", "/api/v1/catalog", ""),
            make_exchange(
                "ex-checkout-1",
                "POST",
                "/api/v1/checkout",
                r#"{"cart_id":"c1","discount":null}"#,
            ),
            make_exchange(
                "ex-refund-2",
                "POST",
                "/api/v1/refund",
                r#"{"order_id":"o9","reason":"null_promo"}"#,
            ),
        ],
    };

    // 1. Broken production server: 200 on healthz/catalog, 500/502 on checkout/refund.
    let broken_srv = spawn_route_server(|_method, path| match path {
        "/healthz" => (200, r#"{"status":"ok"}"#.to_string()),
        "/api/v1/catalog" => (200, r#"{"items":["sku-1"]}"#.to_string()),
        "/api/v1/checkout" => (500, r#"{"error":"panic: null discount_bps"}"#.to_string()),
        "/api/v1/refund" => (502, r#"{"error":"upstream crash"}"#.to_string()),
        _ => (404, r#"{"error":"not_found"}"#.to_string()),
    })
    .await;

    // 2. Incomplete fix server: fixes /checkout (200) but still 500s on /refund.
    let partial_fix_srv = spawn_route_server(|_method, path| match path {
        "/healthz" => (200, r#"{"status":"ok"}"#.to_string()),
        "/api/v1/catalog" => (200, r#"{"items":["sku-1"]}"#.to_string()),
        "/api/v1/checkout" => (200, r#"{"order_id":"ord-100"}"#.to_string()),
        "/api/v1/refund" => (500, r#"{"error":"still broken"}"#.to_string()),
        _ => (404, r#"{"error":"not_found"}"#.to_string()),
    })
    .await;

    // 3. Regressing fix server: fixes both 5xx routes (200), BUT regresses /api/v1/catalog (200 -> 404).
    let regressing_fix_srv = spawn_route_server(|_method, path| match path {
        "/healthz" => (200, r#"{"status":"ok"}"#.to_string()),
        "/api/v1/catalog" => (404, r#"{"error":"accidentally deleted route"}"#.to_string()),
        "/api/v1/checkout" => (200, r#"{"order_id":"ord-100"}"#.to_string()),
        "/api/v1/refund" => (200, r#"{"refunded":true}"#.to_string()),
        _ => (404, r#"{"error":"not_found"}"#.to_string()),
    })
    .await;

    // 4. Clean candidate fix server: resolves both 5xx crashes -> 200 with zero regressions.
    let good_fix_srv = spawn_route_server(|_method, path| match path {
        "/healthz" => (200, r#"{"status":"ok"}"#.to_string()),
        "/api/v1/catalog" => (200, r#"{"items":["sku-1"]}"#.to_string()),
        "/api/v1/checkout" => (200, r#"{"order_id":"ord-100"}"#.to_string()),
        "/api/v1/refund" => (200, r#"{"refunded":true}"#.to_string()),
        _ => (404, r#"{"error":"not_found"}"#.to_string()),
    })
    .await;

    let alert = IncidentAlert {
        incident_id: "INC-4242".to_string(),
        source: AlertSource::PagerDuty,
        service: "checkout-api".to_string(),
        title: "Elevated 5xx rate in checkout-api".to_string(),
        triggered_at_utc: "2026-11-27T12:00:00Z".to_string(),
        failing_route: Some("/api/v1/checkout".to_string()),
        error_rate_pct: Some(50.0),
        metadata: BTreeMap::new(),
    };

    // Compile-time check that `reproduce_and_prove_incident` returns a `Send` future.
    fn assert_send_future<F: std::future::Future + Send>(f: F) -> F {
        f
    }

    // --- Phase A: NotReproduced when broken_origin has zero 5xx ---
    let mut healthy_alert = alert.clone();
    healthy_alert.incident_id = "INC-0000".to_string();
    let (not_repro_report, not_repro_rcpt) = assert_send_future(reproduce_and_prove_incident(
        &fork_mgr,
        &store,
        &signer,
        &config,
        IncidentReproRequest {
            alert: healthy_alert,
            corpus: corpus.clone(),
            broken_origin: good_fix_srv.origin.clone(),
            candidate_fix_origin: None,
            candidate_fix_commit: None,
            repo: "acme/checkout-platform".to_string(),
            fork_target_root: fork_target_root.clone(),
            mask_salt: "repro-salt-2026".to_string(),
            safety_margin_secs: 60,
        },
    ))
    .await
    .expect("run non-reproducing check");
    assert_eq!(not_repro_report.status, IncidentReproStatus::NotReproduced);
    assert_eq!(not_repro_report.before_5xx_count, 0);
    assert!(not_repro_rcpt.is_none());

    // --- Phase B: Reproduce real 500 crash on CoW-forked pre-incident snapshot ---
    let (repro_report, repro_rcpt) = reproduce_and_prove_incident(
        &fork_mgr,
        &store,
        &signer,
        &config,
        IncidentReproRequest {
            alert: alert.clone(),
            corpus: corpus.clone(),
            broken_origin: broken_srv.origin.clone(),
            candidate_fix_origin: None,
            candidate_fix_commit: None,
            repo: "acme/checkout-platform".to_string(),
            fork_target_root: fork_target_root.clone(),
            mask_salt: "repro-salt-2026".to_string(),
            safety_margin_secs: 60,
        },
    )
    .await
    .expect("reproduce incident");

    assert_eq!(repro_report.status, IncidentReproStatus::Reproduced);
    assert_eq!(
        repro_report.selected_snapshot_id.as_deref(),
        Some("snap-clean-pre")
    );
    let actual_fork_id = repro_report
        .repro_fork_id
        .as_deref()
        .expect("repro_fork_id must be set");
    assert!(
        actual_fork_id.starts_with("repro-INC-4242-"),
        "expected collision-resistant hashed fork id, got {actual_fork_id}"
    );
    assert_eq!(repro_report.before_5xx_count, 2);
    assert_eq!(
        repro_report.failing_exchange_ids,
        vec!["ex-checkout-1".to_string(), "ex-refund-2".to_string()]
    );
    assert!(repro_rcpt.is_none());

    // Verify CoW fork directory on disk is network-sealed and PII/secret-masked while parent is intact!
    let forked_dir = fork_target_root.join(actual_fork_id);
    let forked_env = std::fs::read_to_string(forked_dir.join("fixture.env")).expect("forked env");
    assert!(!forked_env.contains("alice.real@customer-domain.com"));
    assert!(!forked_env.contains("sk_live_9876543210abcdefABCDEF"));
    let parent_env =
        std::fs::read_to_string(snap_clean_dir.join("fixture.env")).expect("parent intact");
    assert_eq!(parent_env, raw_fixture);

    let isolation_raw =
        std::fs::read(forked_dir.join(".makefast").join("isolation.json")).expect("isolation.json");
    let isolation: IsolationManifest =
        serde_json::from_slice(&isolation_raw).expect("parse isolation");
    assert!(isolation.network_sealed);
    assert!(Path::new(&forked_dir).exists());

    // --- Phase C1: Reject incomplete candidate fix (still 500s -> FixFailed) ---
    let (failed_500_report, failed_500_rcpt) = reproduce_and_prove_incident(
        &fork_mgr,
        &store,
        &signer,
        &config,
        IncidentReproRequest {
            alert: alert.clone(),
            corpus: corpus.clone(),
            broken_origin: broken_srv.origin.clone(),
            candidate_fix_origin: Some(partial_fix_srv.origin.clone()),
            candidate_fix_commit: Some("badfix111".to_string()),
            repo: "acme/checkout-platform".to_string(),
            fork_target_root: fork_target_root.clone(),
            mask_salt: "repro-salt-2026".to_string(),
            safety_margin_secs: 60,
        },
    )
    .await
    .expect("evaluate incomplete fix");
    assert_eq!(failed_500_report.status, IncidentReproStatus::FixFailed);
    assert_eq!(failed_500_report.after_5xx_count, Some(1));
    assert!(failed_500_report.pr_title.is_none());
    assert!(failed_500_rcpt.is_none());

    // --- Phase C2: Reject regressing candidate fix (0 5xx, but 200 -> 404 on /catalog -> FixFailed) ---
    let (failed_reg_report, failed_reg_rcpt) = reproduce_and_prove_incident(
        &fork_mgr,
        &store,
        &signer,
        &config,
        IncidentReproRequest {
            alert: alert.clone(),
            corpus: corpus.clone(),
            broken_origin: broken_srv.origin.clone(),
            candidate_fix_origin: Some(regressing_fix_srv.origin.clone()),
            candidate_fix_commit: Some("badfix222".to_string()),
            repo: "acme/checkout-platform".to_string(),
            fork_target_root: fork_target_root.clone(),
            mask_salt: "repro-salt-2026".to_string(),
            safety_margin_secs: 60,
        },
    )
    .await
    .expect("evaluate regressing fix");
    assert_eq!(failed_reg_report.status, IncidentReproStatus::FixFailed);
    assert_eq!(failed_reg_report.after_5xx_count, Some(0));
    assert!(failed_reg_rcpt.is_none());

    // --- Phase D: Prove real candidate fix (2 -> 0 5xx, 0 regressions -> FixProven + DSSE + PR) ---
    let (proven_report, proven_rcpt_opt) = reproduce_and_prove_incident(
        &fork_mgr,
        &store,
        &signer,
        &config,
        IncidentReproRequest {
            alert: alert.clone(),
            corpus: corpus.clone(),
            broken_origin: broken_srv.origin.clone(),
            candidate_fix_origin: Some(good_fix_srv.origin.clone()),
            candidate_fix_commit: Some("fix999abc".to_string()),
            repo: "acme/checkout-platform".to_string(),
            fork_target_root: fork_target_root.clone(),
            mask_salt: "repro-salt-2026".to_string(),
            safety_margin_secs: 60,
        },
    )
    .await
    .expect("prove clean fix");

    let receipt = proven_rcpt_opt.expect("FixProven must emit a SignedAuditReceipt");
    assert!(
        verify_receipt(&receipt, &signer.public_key_hex()).expect("verify DSSE signature"),
        "Ed25519 DSSE receipt must verify cleanly"
    );
    assert!(
        receipt.decision.checks_passed,
        "FixProven receipt must record checks_passed=true (not empty-evidence BlockedFailedChecks): {:?}",
        receipt.decision
    );
    assert_eq!(receipt.decision.computed_risk, RiskLevel::Low);
    assert_eq!(receipt.decision.effective_mode, ApprovalMode::Auto);
    assert_eq!(receipt.decision.action, GateAction::AutoMergeAllowed);
    assert!(!receipt.decision.distinct_approver_satisfied);

    // Also verify FixProven in `ask` mode honors human approval (AwaitHumanApproval, not BlockedFailedChecks).
    let mut ask_config = config.clone();
    ask_config.approval.mode = ApprovalMode::Ask;
    let mut ask_alert = alert.clone();
    ask_alert.incident_id = "INC-4242-ASK".to_string();
    let (ask_report, ask_rcpt_opt) = reproduce_and_prove_incident(
        &fork_mgr,
        &store,
        &signer,
        &ask_config,
        IncidentReproRequest {
            alert: ask_alert,
            corpus: corpus.clone(),
            broken_origin: broken_srv.origin.clone(),
            candidate_fix_origin: Some(good_fix_srv.origin.clone()),
            candidate_fix_commit: Some("fix999ask".to_string()),
            repo: "acme/checkout-platform".to_string(),
            fork_target_root: fork_target_root.clone(),
            mask_salt: "repro-salt-2026".to_string(),
            safety_margin_secs: 60,
        },
    )
    .await
    .expect("prove clean fix in ask mode");
    assert_eq!(ask_report.status, IncidentReproStatus::FixProven);
    let ask_receipt = ask_rcpt_opt.expect("FixProven in ask mode must emit receipt");
    assert!(ask_receipt.decision.checks_passed);
    assert_eq!(ask_receipt.decision.effective_mode, ApprovalMode::Ask);
    assert_eq!(ask_receipt.decision.action, GateAction::AwaitHumanApproval);
    assert!(!ask_receipt.decision.distinct_approver_satisfied);

    assert_eq!(proven_report.status, IncidentReproStatus::FixProven);
    assert_eq!(proven_report.before_5xx_count, 2);
    assert_eq!(proven_report.after_5xx_count, Some(0));
    assert_eq!(
        proven_report.proven_fix_commit.as_deref(),
        Some("fix999abc")
    );
    assert_eq!(
        proven_report.receipt_id.as_deref(),
        Some(receipt.receipt_id.as_str())
    );
    assert_eq!(
        proven_report.pr_title.as_deref(),
        Some("Fix(checkout-api): resolve INC-4242 (2 -> 0 5xx proven on replay)")
    );

    let pr_md = proven_report
        .pr_body_markdown
        .as_deref()
        .expect("PR markdown generated");
    assert!(pr_md.contains("2026-11-27T12:00:00Z"));
    assert!(pr_md.contains("snap-clean-pre"));
    assert!(pr_md.contains("ex-checkout-1"));
    assert!(pr_md.contains("ex-refund-2"));
    assert!(pr_md.contains(&receipt.statement_sha256));

    // Verify SQLite persistence round-trip (`get_incident` + `list_incidents`).
    let loaded = store
        .get_incident("INC-4242")
        .expect("query store")
        .expect("incident stored");
    assert_eq!(loaded.status, IncidentReproStatus::FixProven);
    assert_eq!(loaded.pr_title, proven_report.pr_title);

    let all_incidents = store.list_incidents(10).expect("list incidents");
    assert_eq!(all_incidents.len(), 3);
}
