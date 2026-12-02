//! End-to-end Phase 2 cross-subsystem integration test exercising:
//! - `mf-incident` (PagerDuty v3 alert -> pre-incident CoW snapshot -> crash repro -> proven fix PR + DSSE)
//! - `mf-control` (GitHub HMAC webhook -> durable job queue -> SSE stream -> signed VPC runner claim/verify/complete)
//! - `mf-ui` (Air-gapped Web Console `/`, `/api/snapshot` + headless `ratatui` `makefast tui --once`)
//! - `mf-cloud` (`makefast up` AWS & GCP OpenTofu + EKS/GKE + Flux OCI generation)

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fs;
use std::net::SocketAddr;
use std::process::Command;
use std::sync::Arc;

use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_cli::MakefastEngine;
use mf_control::{
    compute_github_signature, verify_job_envelope, ControlPlaneConfig, ControlPlaneServer,
    SignedJobEnvelope,
};
use mf_incident::{parse_alert_webhook, reproduce_and_prove_incident, IncidentReproRequest};
use mf_protocol::{
    DashboardSnapshot, GoldenSnapshotEntry, HttpMessage, IncidentReproStatus, RecordedExchange,
    ReplayCorpus,
};
use mf_ui::start_ui_server;
use tokio::net::TcpListener;

async fn spawn_incident_service(healthy: bool) -> (SocketAddr, tokio::sync::oneshot::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut rx => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { break };
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req: Request<hyper::body::Incoming>| async move {
                            let path = req.uri().path();
                            let (status, body) = match (healthy, path) {
                                (false, "/api/refund") => (500u16, r#"{"error":"nil_currency"}"#),
                                (true, "/api/refund") => (200u16, r#"{"refunded":true}"#),
                                (_, "/api/orders") => (200u16, r#"{"orders":[]}"#),
                                _ => (404u16, r#"{"error":"not_found"}"#),
                            };
                            Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::from_u16(status).unwrap())
                                    .header("content-type", "application/json")
                                    .body(Full::new(Bytes::from_static(body.as_bytes())))
                                    .unwrap(),
                            )
                        });
                        let _ = hyper::server::conn::http1::Builder::new()
                            .serve_connection(io, svc)
                            .await;
                    });
                }
            }
        }
    });

    (addr, tx)
}

async fn http_request(
    addr: SocketAddr,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, BTreeMap<String, String>, Bytes) {
    let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io).await.unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", addr.to_string());
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let req = builder
        .body(Full::new(Bytes::copy_from_slice(body)))
        .unwrap();
    let resp = sender.send_request(req).await.unwrap();
    let status = resp.status().as_u16();
    let mut hdrs = BTreeMap::new();
    for (k, v) in resp.headers() {
        if let Ok(s) = v.to_str() {
            hdrs.insert(k.as_str().to_ascii_lowercase(), s.to_string());
        }
    }
    let collected = resp.into_body().collect().await.unwrap().to_bytes();
    (status, hdrs, collected)
}

#[tokio::test]
async fn phase2_end_to_end_incident_control_plane_ui_tui_and_cloud_up() {
    let temp = tempfile::tempdir().unwrap();
    let repo_root = temp.path().join("payments-platform");
    fs::create_dir_all(&repo_root).unwrap();

    let bin = env!("CARGO_BIN_EXE_makefast");

    // 1. Initialize Makefast repo via CLI
    let init_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "init",
            "--name",
            "payments-platform",
            "--mode",
            "ask",
        ])
        .output()
        .unwrap();
    assert!(init_out.status.success());

    // 2. Seed a pre-incident Golden Snapshot and run PagerDuty -> Crash Repro -> Fix Proof
    let snap_dir = temp.path().join("golden-snap-1358");
    fs::create_dir_all(&snap_dir).unwrap();
    fs::write(
        snap_dir.join("users.sql"),
        "INSERT INTO users VALUES ('ops@acme.io', 'sk_live_secret999');\n",
    )
    .unwrap();

    let engine = Arc::new(MakefastEngine::open_or_default(&repo_root).unwrap());
    engine
        .incident_store()
        .register_snapshot(&GoldenSnapshotEntry {
            snapshot_id: "snap-20261127-1358".to_string(),
            created_at_utc: "2026-11-27T13:58:00Z".to_string(),
            path: snap_dir.to_string_lossy().into_owned(),
            commit_sha: "aaaa111".to_string(),
        })
        .unwrap();

    let pd_payload = r#"{
      "event": {
        "event_type": "incident.triggered",
        "occurred_at": "2026-11-27T14:02:00Z",
        "data": {
          "id": "INC-9001",
          "title": "5xx spike on /api/refund",
          "service": { "summary": "payments-platform" }
        }
      }
    }"#;
    let alert = parse_alert_webhook(None, pd_payload).unwrap();
    // Regression checks for non-ASCII UTF-8 HMAC header & i64::MIN / microsecond timestamps
    assert!(!mf_incident::verify_webhook_hmac(b"sec", "éé", b"{}"));
    assert!(!mf_incident::verify_webhook_hmac(b"sec", "aaaaaaaé", b"{}"));
    let _ = parse_alert_webhook(
        None,
        r#"{"alert_id":"dd-1","title":"t","service":"s","last_updated":-9223372036854775808}"#,
    );
    let micro_alert = parse_alert_webhook(
        None,
        r#"{"alert_id":"dd-2","title":"t","service":"s","last_updated":1764252000000000}"#,
    )
    .unwrap();
    assert!(micro_alert.triggered_at_utc.starts_with("2025-11-27"));

    let corpus = ReplayCorpus {
        corpus_id: "inc-9001-burst".to_string(),
        created_at_utc: "2026-11-27T14:02:05Z".to_string(),
        pii_scrubbed: true,
        exchanges: vec![
            RecordedExchange {
                exchange_id: "ex-ok-1".to_string(),
                recorded_at_utc: "2026-11-27T14:01:50Z".to_string(),
                inbound_request: HttpMessage {
                    method: Some("GET".to_string()),
                    path: Some("/api/orders".to_string()),
                    ..Default::default()
                },
                recorded_response: HttpMessage {
                    status: Some(200),
                    ..Default::default()
                },
                outbound_calls: Vec::new(),
                sql_query_count: Some(1),
            },
            RecordedExchange {
                exchange_id: "ex-crash-2".to_string(),
                recorded_at_utc: "2026-11-27T14:01:58Z".to_string(),
                inbound_request: HttpMessage {
                    method: Some("POST".to_string()),
                    path: Some("/api/refund".to_string()),
                    body_utf8: r#"{"order_id":77}"#.to_string(),
                    ..Default::default()
                },
                recorded_response: HttpMessage {
                    status: Some(500),
                    ..Default::default()
                },
                outbound_calls: Vec::new(),
                sql_query_count: Some(2),
            },
        ],
    };

    let (broken_addr, stop_broken) = spawn_incident_service(false).await;
    let (fixed_addr, stop_fixed) = spawn_incident_service(true).await;

    let fork_target = engine.state_dir().join("forks");
    fs::create_dir_all(&fork_target).unwrap();

    let (inc_report, inc_receipt) = reproduce_and_prove_incident(
        engine.fork_manager(),
        engine.incident_store(),
        engine.signer(),
        engine.config(),
        IncidentReproRequest {
            alert,
            corpus,
            broken_origin: format!("http://{broken_addr}"),
            candidate_fix_origin: Some(format!("http://{fixed_addr}")),
            candidate_fix_commit: Some("bbbb222".to_string()),
            repo: "acme/payments".to_string(),
            fork_target_root: fork_target,
            mask_salt: "phase2-salt".to_string(),
            safety_margin_secs: 60,
        },
    )
    .await
    .unwrap();

    assert_eq!(inc_report.status, IncidentReproStatus::FixProven);
    assert_eq!(inc_report.before_5xx_count, 1);
    assert_eq!(inc_report.after_5xx_count, Some(0));
    let saved_rcpt = inc_receipt.expect("DSSE receipt for proven incident fix");
    engine.store().save_receipt(&saved_rcpt).unwrap();

    // 3. Boot ControlPlaneServer, ingest HMAC-signed GitHub PR webhook, stream SSE, and claim signed job
    let webhook_secret = b"whsec_super_secret";
    let cp_server = Arc::new(ControlPlaneServer::new(
        Arc::clone(engine.job_queue()),
        engine.store_arc(),
        Arc::new(engine.cluster_job_signer()),
        ControlPlaneConfig {
            webhook_secret: Some(webhook_secret.to_vec()),
            agent_bearer_token: Some("vpc-runner-token-1".to_string()),
        },
    ));
    let cp_handle = cp_server
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();

    let gh_pr_body = br#"{
      "action": "synchronize",
      "number": 88,
      "repository": { "full_name": "acme/payments" },
      "pull_request": { "number": 88, "head": { "sha": "cccc333" } }
    }"#;
    let sig_hdr = compute_github_signature(webhook_secret, gh_pr_body);
    let (wh_status, _, _) = http_request(
        cp_handle.local_addr(),
        "POST",
        "/webhooks/github",
        &[
            ("x-github-event", "pull_request"),
            ("x-hub-signature-256", &sig_hdr),
            ("content-type", "application/json"),
        ],
        gh_pr_body,
    )
    .await;
    assert_eq!(wh_status, 202);

    // Dial-out VPC runner claims signed job envelope & verifies Ed25519 signature!
    let (claim_status, _, claim_bytes) = http_request(
        cp_handle.local_addr(),
        "POST",
        "/api/v1/jobs/claim",
        &[
            ("authorization", "Bearer vpc-runner-token-1"),
            ("content-type", "application/json"),
        ],
        br#"{"worker_id":"aws-fork-runner-01"}"#,
    )
    .await;
    assert_eq!(claim_status, 200);
    let envelope: SignedJobEnvelope = serde_json::from_slice(&claim_bytes).unwrap();
    assert!(verify_job_envelope(&envelope, &engine.public_key_hex()).unwrap());
    assert_eq!(envelope.job.pr_number, Some(88));

    let complete_payload = serde_json::json!({
        "job_id": envelope.job.job_id,
        "worker_id": "aws-fork-runner-01"
    });
    let (comp_status, _, _) = http_request(
        cp_handle.local_addr(),
        "POST",
        "/api/v1/jobs/complete",
        &[
            ("authorization", "Bearer vpc-runner-token-1"),
            ("content-type", "application/json"),
        ],
        complete_payload.to_string().as_bytes(),
    )
    .await;
    assert_eq!(comp_status, 200);

    // Check SSE buffered event replay (`?once=true`): unauthenticated fails with 401, Bearer succeeds
    let (sse_unauth_status, _, _) = http_request(
        cp_handle.local_addr(),
        "GET",
        "/api/v1/events?once=true",
        &[],
        b"",
    )
    .await;
    assert_eq!(sse_unauth_status, 401);

    let (sse_status, sse_hdrs, sse_bytes) = http_request(
        cp_handle.local_addr(),
        "GET",
        "/api/v1/events?once=true",
        &[("authorization", "Bearer vpc-runner-token-1")],
        b"",
    )
    .await;
    assert_eq!(sse_status, 200);
    assert!(sse_hdrs["content-type"].starts_with("text/event-stream"));
    let sse_text = String::from_utf8_lossy(&sse_bytes);
    assert!(sse_text.contains("event: makefast"));

    // 4. Boot embedded Air-Gapped Web Console (`makefast ui`) and verify live DashboardSnapshot
    let ui_engine = Arc::clone(&engine);
    let ui_handle = start_ui_server(
        "127.0.0.1:0".parse().unwrap(),
        Arc::new(move || ui_engine.dashboard_snapshot()),
    )
    .await
    .unwrap();

    let (idx_status, idx_hdrs, idx_bytes) =
        http_request(ui_handle.local_addr(), "GET", "/", &[], b"").await;
    assert_eq!(idx_status, 200);
    assert!(idx_hdrs.contains_key("content-security-policy"));
    let html = String::from_utf8_lossy(&idx_bytes);
    assert!(!html.contains("https://"));

    let (snap_status, _, snap_bytes) =
        http_request(ui_handle.local_addr(), "GET", "/api/snapshot", &[], b"").await;
    assert_eq!(snap_status, 200);
    let dash: DashboardSnapshot = serde_json::from_slice(&snap_bytes).unwrap();
    assert_eq!(dash.project_name, "payments-platform");
    assert_eq!(dash.recent_incidents.len(), 1);
    assert_eq!(dash.recent_receipts.len(), 1);
    assert_eq!(dash.queued_jobs.len(), 1);

    // 5. Verify `makefast tui --once` headless rendering & `makefast up` AWS + GCP OpenTofu generation
    let tui_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "tui",
            "--once",
            "--tab",
            "incidents",
        ])
        .output()
        .unwrap();
    assert!(tui_out.status.success());
    let tui_str = String::from_utf8_lossy(&tui_out.stdout);
    assert!(tui_str.contains("INC-9001"));

    let aws_out_dir = temp.path().join("gen-aws");
    let up_aws = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "up",
            "--cloud",
            "aws",
            "--k8s",
            "--flux",
            "--out",
            aws_out_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(up_aws.status.success());
    assert!(aws_out_dir.join("infra/aws/fork_pool.tf").is_file());
    assert!(aws_out_dir.join("gitops/flux-oci-sync.yaml").is_file());

    let gcp_out_dir = temp.path().join("gen-gcp");
    let up_gcp = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "up",
            "--cloud",
            "gcp",
            "--k8s",
            "--flux",
            "--out",
            gcp_out_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(up_gcp.status.success());
    assert!(gcp_out_dir.join("infra/gcp/fork_pool.tf").is_file());

    ui_handle.shutdown().await;
    cp_handle.shutdown().await;
    let _ = stop_broken.send(());
    let _ = stop_fixed.send(());
}
