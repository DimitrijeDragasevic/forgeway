use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use bytes::Bytes;
use hmac::{Hmac, Mac};
use http::{header, Request, Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_fork::ForkManager;
use mf_gate::ReceiptSigner;
use mf_incident::{
    build_repro_fork_id, reproduce_and_prove_incident, verify_webhook_hmac_with_freshness,
    IncidentReproRequest, IncidentStore, WebhookReplayGuard,
};
use mf_protocol::{
    AlertSource, GoldenSnapshotEntry, HttpMessage, IncidentAlert, IncidentReproStatus,
    MakefastConfig, RecordedExchange, ReplayCorpus,
};
use proptest::prelude::*;
use serde_json::Value;
use sha2::Sha256;
use tempfile::TempDir;
use tokio::net::TcpListener;

type HmacSha256 = Hmac<Sha256>;

fn sign_body(secret: &[u8], body: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret).unwrap();
    mac.update(body);
    format!("v1={}", hex::encode(mac.finalize().into_bytes()))
}

type MockHttpHandler = Arc<dyn Fn(&str) -> (StatusCode, &'static str, &'static str) + Send + Sync>;

async fn spawn_mock_http(handler: MockHttpHandler) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let h = Arc::clone(&handler);
            tokio::spawn(async move {
                let svc = service_fn(move |req: Request<Incoming>| {
                    let h = Arc::clone(&h);
                    async move {
                        let (status, ct, body) = h(req.uri().path());
                        Ok::<_, Infallible>(
                            Response::builder()
                                .status(status)
                                .header(header::CONTENT_TYPE, ct)
                                .body(Full::new(Bytes::from_static(body.as_bytes())))
                                .unwrap(),
                        )
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });
    (format!("http://{addr}"), handle)
}

fn sample_alert(id: &str, title: &str) -> IncidentAlert {
    IncidentAlert {
        incident_id: id.to_string(),
        source: AlertSource::PagerDuty,
        service: "checkout-api".to_string(),
        title: title.to_string(),
        triggered_at_utc: "2026-12-07T12:00:00Z".to_string(),
        failing_route: Some("/pay".to_string()),
        error_rate_pct: Some(100.0),
        metadata: BTreeMap::new(),
    }
}

fn sample_corpus() -> ReplayCorpus {
    ReplayCorpus {
        corpus_id: "corp-sec-test".to_string(),
        created_at_utc: "2026-12-07T12:00:00Z".to_string(),
        pii_scrubbed: true,
        exchanges: vec![
            RecordedExchange {
                exchange_id: "ex-pay".to_string(),
                recorded_at_utc: "2026-12-07T12:00:00Z".to_string(),
                inbound_request: HttpMessage {
                    method: Some("POST".to_string()),
                    path: Some("/pay".to_string()),
                    status: None,
                    headers: BTreeMap::new(),
                    body_utf8: r#"{"amount":10}"#.to_string(),
                },
                recorded_response: HttpMessage {
                    method: None,
                    path: None,
                    status: Some(500),
                    headers: BTreeMap::new(),
                    body_utf8: String::new(),
                },
                outbound_calls: Vec::new(),
                sql_query_count: None,
            },
            RecordedExchange {
                exchange_id: "ex-health".to_string(),
                recorded_at_utc: "2026-12-07T12:00:01Z".to_string(),
                inbound_request: HttpMessage {
                    method: Some("GET".to_string()),
                    path: Some("/health".to_string()),
                    status: None,
                    headers: BTreeMap::new(),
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
                sql_query_count: None,
            },
        ],
    }
}

#[tokio::test]
async fn new_12_rejects_404_fix_and_body_regression_and_never_fabricates_trifork() {
    let tmp = TempDir::new().unwrap();
    let fork_mgr = ForkManager::new(tmp.path().join("meta")).unwrap();
    let store = IncidentStore::open_in_memory().unwrap();
    let signer = ReceiptSigner::generate();
    let cfg = MakefastConfig::named("checkout-api");

    let (broken_origin, h_broken) = spawn_mock_http(Arc::new(|path| match path {
        "/pay" => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "application/json",
            r#"{"err":"panic"}"#,
        ),
        _ => (
            StatusCode::OK,
            "application/json",
            r#"{"ok":true,"items":2}"#,
        ),
    }))
    .await;

    // 1. "Fix" that turns 500 into 404 MUST be rejected as FixFailed!
    let (fix_404_origin, h_404) = spawn_mock_http(Arc::new(|path| match path {
        "/pay" => (
            StatusCode::NOT_FOUND,
            "application/json",
            r#"{"err":"not found"}"#,
        ),
        _ => (
            StatusCode::OK,
            "application/json",
            r#"{"ok":true,"items":2}"#,
        ),
    }))
    .await;
    let (rep_404, rcpt_404) = reproduce_and_prove_incident(
        &fork_mgr,
        &store,
        &signer,
        &cfg,
        IncidentReproRequest {
            alert: sample_alert("INC-404", "crash"),
            corpus: sample_corpus(),
            broken_origin: broken_origin.clone(),
            candidate_fix_origin: Some(fix_404_origin),
            candidate_fix_commit: Some("bad404".to_string()),
            repo: "acme/checkout".to_string(),
            fork_target_root: tmp.path().join("forks"),
            mask_salt: String::new(),
            safety_margin_secs: 60,
        },
    )
    .await
    .unwrap();
    assert_eq!(rep_404.status, IncidentReproStatus::FixFailed);
    assert!(rcpt_404.is_none());

    // 2. "Fix" that silently alters body of previously passing 200 exchange MUST be FixFailed!
    let (fix_body_reg_origin, h_body_reg) = spawn_mock_http(Arc::new(|path| match path {
        "/pay" => (StatusCode::OK, "application/json", r#"{"paid":true}"#),
        _ => (
            StatusCode::OK,
            "application/json",
            r#"{"ok":false,"items":0}"#,
        ),
    }))
    .await;
    let (rep_reg, rcpt_reg) = reproduce_and_prove_incident(
        &fork_mgr,
        &store,
        &signer,
        &cfg,
        IncidentReproRequest {
            alert: sample_alert("INC-BODYREG", "crash"),
            corpus: sample_corpus(),
            broken_origin: broken_origin.clone(),
            candidate_fix_origin: Some(fix_body_reg_origin),
            candidate_fix_commit: Some("badbody".to_string()),
            repo: "acme/checkout".to_string(),
            fork_target_root: tmp.path().join("forks"),
            mask_salt: String::new(),
            safety_margin_secs: 60,
        },
    )
    .await
    .unwrap();
    assert_eq!(rep_reg.status, IncidentReproStatus::FixFailed);
    assert!(rcpt_reg.is_none());

    // 3. Real clean fix produces FixProven, escapes untrusted Markdown, and NEVER fabricates TriForkProofReport
    let (good_origin, h_good) = spawn_mock_http(Arc::new(|path| match path {
        "/pay" => (StatusCode::OK, "application/json", r#"{"paid":true}"#),
        _ => (
            StatusCode::OK,
            "application/json",
            r#"{"ok":true,"items":2}"#,
        ),
    }))
    .await;
    let (rep_ok, rcpt_ok) = reproduce_and_prove_incident(
        &fork_mgr,
        &store,
        &signer,
        &cfg,
        IncidentReproRequest {
            alert: sample_alert(
                "INC-CLEAN",
                "Crash\n[phish](https://evil.test)<script>alert(1)</script>",
            ),
            corpus: sample_corpus(),
            broken_origin,
            candidate_fix_origin: Some(good_origin),
            candidate_fix_commit: Some("goodfix".to_string()),
            repo: "acme/checkout".to_string(),
            fork_target_root: tmp.path().join("forks"),
            mask_salt: String::new(),
            safety_margin_secs: 60,
        },
    )
    .await
    .unwrap();
    assert_eq!(rep_ok.status, IncidentReproStatus::FixProven);
    let pr_md = rep_ok.pr_body_markdown.as_deref().unwrap();
    assert!(!pr_md.contains("<script>"));
    assert!(!pr_md.contains("[phish](https://evil.test)"));

    let rcpt = rcpt_ok.expect("receipt emitted");
    let stmt: Value = serde_json::from_slice(
        &BASE64_STANDARD
            .decode(&rcpt.envelope.payload_base64)
            .unwrap(),
    )
    .unwrap();
    let reasons = stmt["predicate"]["decision"]["reasons"]
        .as_array()
        .expect("decision reasons present");
    let joined_reasons: String = reasons
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !joined_reasons.contains("Tri-Fork"),
        "incident reproducer must never fabricate a Tri-Fork proof report: {joined_reasons}"
    );
    assert!(
        joined_reasons.contains("Incident INC-CLEAN fix proven"),
        "receipt decision must carry explicit incident fix replay evidence: {joined_reasons}"
    );

    h_broken.abort();
    h_404.abort();
    h_body_reg.abort();
    h_good.abort();
}

#[tokio::test]
async fn h6_3_ssrf_origin_rejection_symlink_stale_dir_rejection_and_webhook_replay_guard() {
    let tmp = TempDir::new().unwrap();
    let fork_mgr = ForkManager::new(tmp.path().join("meta")).unwrap();
    let store = IncidentStore::open_in_memory().unwrap();
    let signer = ReceiptSigner::generate();
    let cfg = MakefastConfig::named("checkout-api");

    // 1. SSRF non-loopback origin rejected immediately
    let ssrf_err = reproduce_and_prove_incident(
        &fork_mgr,
        &store,
        &signer,
        &cfg,
        IncidentReproRequest {
            alert: sample_alert("INC-SSRF", "ssrf"),
            corpus: sample_corpus(),
            broken_origin: "http://169.254.169.254/latest/meta-data".to_string(),
            candidate_fix_origin: None,
            candidate_fix_commit: None,
            repo: "acme/checkout".to_string(),
            fork_target_root: tmp.path().join("forks"),
            mask_salt: String::new(),
            safety_margin_secs: 60,
        },
    )
    .await
    .expect_err("non-loopback broken_origin must be rejected");
    assert!(ssrf_err.to_string().contains("non-loopback"));

    // 2. Symlinked stale fork directory MUST be rejected without deleting target!
    #[cfg(unix)]
    {
        let snap_dir = tmp.path().join("snap-pre");
        std::fs::create_dir_all(&snap_dir).unwrap();
        std::fs::write(snap_dir.join("data.txt"), "ok").unwrap();
        store
            .register_snapshot(&GoldenSnapshotEntry {
                snapshot_id: "snap-1".to_string(),
                commit_sha: "abc".to_string(),
                created_at_utc: "2026-12-07T11:50:00Z".to_string(),
                path: snap_dir.to_string_lossy().into_owned(),
            })
            .unwrap();

        let victim_dir = tmp.path().join("victim-do-not-delete");
        std::fs::create_dir_all(&victim_dir).unwrap();
        std::fs::write(victim_dir.join("precious.txt"), "keep-me").unwrap();

        let forks_root = tmp.path().join("forks-sym");
        std::fs::create_dir_all(&forks_root).unwrap();
        let expected_fork_id = build_repro_fork_id("INC-SYM");
        std::os::unix::fs::symlink(&victim_dir, forks_root.join(&expected_fork_id)).unwrap();

        let sym_err = reproduce_and_prove_incident(
            &fork_mgr,
            &store,
            &signer,
            &cfg,
            IncidentReproRequest {
                alert: sample_alert("INC-SYM", "symlink"),
                corpus: sample_corpus(),
                broken_origin: "http://127.0.0.1:9".to_string(),
                candidate_fix_origin: None,
                candidate_fix_commit: None,
                repo: "acme/checkout".to_string(),
                fork_target_root: forks_root,
                mask_salt: String::new(),
                safety_margin_secs: 60,
            },
        )
        .await
        .expect_err("symlinked stale fork dir must be rejected");
        assert!(sym_err.to_string().contains("symlink"));
        assert!(
            victim_dir.join("precious.txt").exists(),
            "symlink target must never be deleted!"
        );
    }

    // 3. Collision-resistant fork IDs
    assert_ne!(build_repro_fork_id("INC/1"), build_repro_fork_id("INC-1"));
    assert_ne!(build_repro_fork_id("INC:1"), build_repro_fork_id("INC_1"));

    // 4. Webhook freshness + replay guard
    let secret = b"pd-secret";
    let body = br#"{"event":{"id":"e1"}}"#;
    let sig = sign_body(secret, body);
    assert!(verify_webhook_hmac_with_freshness(
        secret,
        "1733500000",
        &sig,
        body,
        300,
        1733500100
    ));
    assert!(!verify_webhook_hmac_with_freshness(
        secret,
        "1733400000",
        &sig,
        body,
        300,
        1733500100
    ));

    let guard = WebhookReplayGuard::new(32);
    assert!(guard.verify_and_record(secret, "1733500000", &sig, body, 300, 1733500050));
    assert!(!guard.verify_and_record(secret, "1733500000", &sig, body, 300, 1733500060));
}

proptest! {
    #[test]
    fn prop_build_repro_fork_id_distinct_ids_never_collide_on_separator_substitution(
        prefix in "[A-Z]{2,6}",
        num in 1u32..10_000,
    ) {
        let a = format!("{prefix}/{num}");
        let b = format!("{prefix}-{num}");
        prop_assert_ne!(build_repro_fork_id(&a), build_repro_fork_id(&b));
        prop_assert!(build_repro_fork_id(&a).len() <= 120);
    }
}
