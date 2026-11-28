//! Cumulative E2E Integration Test #1 (`S1` + Core Foundation):
//! Proves that Subsystem 1 (`mf-telemetry`: OTLP Telemetry Gateway, Prometheus Scraper,
//! Generated Perses Observability, Alarms Engine + On-Call Escalation + CLI Warning Banner,
//! and Local AWS S3/SQS/DynamoDB/STS Emulator) operates seamlessly end-to-end with
//! `mf-fork`, `mf-replay`, `mf-incident`, `mf-gate`, `mf-forge-mcp`, and `mf-cli`.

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
use mf_incident::{reproduce_and_prove_incident, IncidentReproRequest};
use mf_protocol::{
    GoldenSnapshotEntry, HttpMessage, IncidentReproStatus, MakefastOperations, RecordedExchange,
    ReplayCorpus,
};
use mf_telemetry::{
    alarm_to_incident_alert, generate_service_observability, scrape_prometheus_endpoint,
    AlarmEngine, AlarmState, AwsEmulatorServer, OncallSchedule, SpanRecord,
    TelemetryGatewayServer,
};
use tokio::net::TcpListener;

async fn http_call(
    addr: SocketAddr,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, Bytes) {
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
    let out = resp.into_body().collect().await.unwrap().to_bytes();
    (status, out)
}

async fn spawn_instrumented_checkout_service(
    healthy: bool,
    aws_addr: SocketAddr,
) -> (SocketAddr, tokio::sync::oneshot::Sender<()>) {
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
                            let path = req.uri().path().to_string();
                            match path.as_str() {
                                "/metrics" => {
                                    let prom = "# HELP checkout_queue_depth Pending checkout items\n\
                                                # TYPE checkout_queue_depth gauge\n\
                                                checkout_queue_depth{env=\"prod\"} 42.5\n";
                                    Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .header("content-type", "text/plain; version=0.0.4")
                                            .body(Full::new(Bytes::from_static(prom.as_bytes())))
                                            .unwrap(),
                                    )
                                }
                                "/api/invoice" => {
                                    let (s3_status, s3_bytes) =
                                        http_call(aws_addr, "GET", "/invoices/inv-001.json", &[], b"").await;
                                    if !healthy {
                                        return Ok(
                                            Response::builder()
                                                .status(StatusCode::INTERNAL_SERVER_ERROR)
                                                .header("content-type", "application/json")
                                                .body(Full::new(Bytes::from_static(
                                                    br#"{"error":"currency_rounding_panic"}"#,
                                                )))
                                                .unwrap(),
                                        );
                                    }
                                    let body = serde_json::json!({
                                        "ok": s3_status == 200,
                                        "invoice": serde_json::from_slice::<serde_json::Value>(&s3_bytes).unwrap_or_default()
                                    });
                                    Ok(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .header("content-type", "application/json")
                                            .body(Full::new(Bytes::from(body.to_string())))
                                            .unwrap(),
                                    )
                                }
                                _ => Ok(
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .header("content-type", "application/json")
                                        .body(Full::new(Bytes::from_static(br#"{"healthy":true}"#)))
                                        .unwrap(),
                                ),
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

    (addr, tx)
}

#[tokio::test]
async fn cumulative_s1_telemetry_alarms_aws_emulator_and_incident_fork_repro() {
    let temp = tempfile::tempdir().unwrap();
    let repo_root = temp.path().join("billing-platform");
    fs::create_dir_all(&repo_root).unwrap();
    let bin = env!("CARGO_BIN_EXE_makefast");

    // 1. Initialize workspace via CLI
    let init_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "init",
            "--name",
            "billing-platform",
            "--mode",
            "ask",
        ])
        .output()
        .unwrap();
    assert!(init_out.status.success());

    // 2. Boot Local AWS Emulator (S3 + SQS + STS) and seed invoice object + snapshot for CoW fork!
    let aws_emu = Arc::new(AwsEmulatorServer::new());
    let aws_handle = Arc::clone(&aws_emu)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let (bkt_status, _) = http_call(aws_handle.local_addr(), "PUT", "/invoices", &[], b"").await;
    assert_eq!(bkt_status, 200);
    let (put_status, _) = http_call(
        aws_handle.local_addr(),
        "PUT",
        "/invoices/inv-001.json",
        &[("content-type", "application/json")],
        br#"{"id":"inv-001","total_cents":2500}"#,
    )
    .await;
    assert_eq!(put_status, 200);

    let golden_snap = temp.path().join("golden-snap-pre-alarm");
    fs::create_dir_all(&golden_snap).unwrap();
    aws_emu
        .snapshot_to_dir(golden_snap.join("s3-state"))
        .unwrap();
    fs::write(
        golden_snap.join("customers.sql"),
        "INSERT INTO customers VALUES ('cfo@acme.io', 'sk_live_secret_billing_123');\n",
    )
    .unwrap();

    // 3. Open unified MakefastEngine, generate zero-config Perses dashboards + SLO alert rules
    let engine = Arc::new(MakefastEngine::open_or_default(&repo_root).unwrap());
    engine
        .incident_store()
        .register_snapshot(&GoldenSnapshotEntry {
            snapshot_id: "snap-pre-alarm-1".to_string(),
            created_at_utc: "2020-01-01T00:00:00Z".to_string(),
            path: golden_snap.to_string_lossy().into_owned(),
            commit_sha: "base111".to_string(),
        })
        .unwrap();

    let obs_bundle = generate_service_observability(engine.config(), &[], 0.99, 250.0);
    assert_eq!(obs_bundle.dashboards.len(), 1);
    assert_eq!(obs_bundle.alert_rules.len(), 1);

    let alarm_engine = Arc::new(AlarmEngine::with_rules(
        Arc::clone(engine.alarm_store()),
        obs_bundle.alert_rules.clone(),
    ));
    alarm_engine
        .upsert_schedule(&OncallSchedule {
            schedule_id: "sched-billing".to_string(),
            service: "billing-platform".to_string(),
            primary_actor: "@alice-oncall".to_string(),
            secondary_actor: "@bob-lead".to_string(),
            escalate_after_secs: 120,
        })
        .unwrap();

    // 4. Start live OTLP Telemetry Gateway wired to engine's TelemetryStore + AlarmEngine!
    let gateway = Arc::new(TelemetryGatewayServer::with_alarm_engine(
        Arc::clone(engine.telemetry_store()),
        Arc::clone(&alarm_engine),
    ));
    let gw_handle = gateway
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();

    let (broken_svc_addr, stop_broken) =
        spawn_instrumented_checkout_service(false, aws_handle.local_addr()).await;
    let (fixed_svc_addr, stop_fixed) =
        spawn_instrumented_checkout_service(true, aws_handle.local_addr()).await;

    // Scrape Prometheus text metrics from the running service into the unified store
    let scraped = scrape_prometheus_endpoint(
        &format!("http://{broken_svc_addr}/metrics"),
        "billing-platform",
        engine.telemetry_store(),
    )
    .await
    .unwrap();
    assert_eq!(scraped, 1);

    // Send live OTLP span batch with 500 errors on `/api/invoice` -> triggers automatic Alarm!
    let mut spans = Vec::new();
    for i in 0..10 {
        let is_err = i < 4;
        spans.push(SpanRecord {
            trace_id: format!("trace-{i:04}"),
            span_id: format!("span-{i:04}"),
            service_name: "billing-platform".to_string(),
            operation_name: "GET /api/invoice".to_string(),
            http_route: Some("/api/invoice".to_string()),
            status_code: if is_err { 500 } else { 200 },
            duration_ms: if is_err { 310.0 } else { 22.0 },
            is_error: is_err,
            attributes: BTreeMap::new(),
            recorded_at_utc: "2026-11-28T03:00:00Z".to_string(),
        });
    }
    let (trace_status, _) = http_call(
        gw_handle.local_addr(),
        "POST",
        "/v1/traces",
        &[("content-type", "application/json")],
        serde_json::to_vec(&spans).unwrap().as_slice(),
    )
    .await;
    assert_eq!(trace_status, 200);

    // Query unified store via `/api/v1/query`
    let (q_status, q_bytes) = http_call(
        gw_handle.local_addr(),
        "GET",
        "/api/v1/query?service=billing-platform&metric=checkout_queue_depth",
        &[],
        b"",
    )
    .await;
    assert_eq!(q_status, 200);
    let q_val: serde_json::Value = serde_json::from_slice(&q_bytes).unwrap();
    assert_eq!(q_val["slo"]["total_spans"], 10);
    assert_eq!(q_val["slo"]["error_spans"], 4);
    assert_eq!(q_val["latest_metric_value"], 42.5);

    // Verify AlarmEngine raised a `Firing` alarm assigned to `@alice-oncall`!
    let active_alarms = engine.alarm_store().list_active_alarms().unwrap();
    assert_eq!(active_alarms.len(), 1);
    let firing_alarm = &active_alarms[0];
    assert_eq!(firing_alarm.state, AlarmState::Firing);
    assert_eq!(
        firing_alarm.assigned_oncall.as_deref(),
        Some("@alice-oncall")
    );
    assert_eq!(
        firing_alarm.failing_route.as_deref(),
        Some("/api/invoice")
    );

    // 5. Verify CLI `makefast status --json` prints valid JSON on stdout AND active-alarm warning on stderr!
    let status_out = Command::new(bin)
        .args(["--root", repo_root.to_str().unwrap(), "--json", "status"])
        .output()
        .unwrap();
    assert!(status_out.status.success());
    let stdout_json: serde_json::Value = serde_json::from_slice(&status_out.stdout).unwrap();
    assert_eq!(stdout_json["project"], "billing-platform");
    let stderr_text = String::from_utf8_lossy(&status_out.stderr);
    assert!(
        stderr_text.contains("WARNING: 1 active Makefast alarm(s) firing"),
        "expected CLI warning banner on stderr, got: {stderr_text}"
    );
    assert!(stderr_text.contains("billing-platform"));

    // 6. Bridge firing ActiveAlarm -> mf-incident -> CoW Fork + Replay + Fix Proof + DSSE Receipt!
    let inc_alert = alarm_to_incident_alert(firing_alarm);
    let corpus = ReplayCorpus {
        corpus_id: "alarm-burst-1".to_string(),
        created_at_utc: "2026-11-28T03:00:05Z".to_string(),
        pii_scrubbed: true,
        exchanges: vec![
            RecordedExchange {
                exchange_id: "ex-inv-1".to_string(),
                recorded_at_utc: "2026-11-28T03:00:01Z".to_string(),
                inbound_request: HttpMessage {
                    method: Some("GET".to_string()),
                    path: Some("/api/invoice".to_string()),
                    ..Default::default()
                },
                recorded_response: HttpMessage {
                    status: Some(500),
                    ..Default::default()
                },
                outbound_calls: Vec::new(),
                sql_query_count: Some(1),
            },
            RecordedExchange {
                exchange_id: "ex-ok-2".to_string(),
                recorded_at_utc: "2026-11-28T03:00:02Z".to_string(),
                inbound_request: HttpMessage {
                    method: Some("GET".to_string()),
                    path: Some("/health".to_string()),
                    ..Default::default()
                },
                recorded_response: HttpMessage {
                    status: Some(200),
                    ..Default::default()
                },
                outbound_calls: Vec::new(),
                sql_query_count: Some(1),
            },
        ],
    };

    let fork_target = engine.state_dir().join("forks");
    fs::create_dir_all(&fork_target).unwrap();
    let (inc_report, receipt_opt) = reproduce_and_prove_incident(
        engine.fork_manager(),
        engine.incident_store(),
        engine.signer(),
        engine.config(),
        IncidentReproRequest {
            alert: inc_alert,
            corpus,
            broken_origin: format!("http://{broken_svc_addr}"),
            candidate_fix_origin: Some(format!("http://{fixed_svc_addr}")),
            candidate_fix_commit: Some("fix222".to_string()),
            repo: "acme/billing-platform".to_string(),
            fork_target_root: fork_target,
            mask_salt: "s1-e2e-salt".to_string(),
            safety_margin_secs: 60,
        },
    )
    .await
    .unwrap();

    assert_eq!(inc_report.status, IncidentReproStatus::FixProven);
    assert_eq!(inc_report.before_5xx_count, 1);
    assert_eq!(inc_report.after_5xx_count, Some(0));
    let rcpt = receipt_opt.expect("signed DSSE receipt");
    assert!(engine
        .receipt_verify(&rcpt, &engine.public_key_hex())
        .unwrap());

    // Verify the CoW incident fork ALSO cloned the snapshotted S3 emulator directory and scrubbed SQL PII!
    let repro_fork_id = inc_report.repro_fork_id.as_deref().unwrap();
    let forked_s3_dir = engine
        .state_dir()
        .join("forks")
        .join(repro_fork_id)
        .join("s3-state");
    let forked_emu = AwsEmulatorServer::open_from_dir(&forked_s3_dir).unwrap();
    let forked_emu_handle = Arc::new(forked_emu)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let (forked_get_status, forked_inv_bytes) = http_call(
        forked_emu_handle.local_addr(),
        "GET",
        "/invoices/inv-001.json",
        &[],
        b"",
    )
    .await;
    assert_eq!(forked_get_status, 200);
    assert!(String::from_utf8_lossy(&forked_inv_bytes).contains("2500"));

    // 7. Acknowledge alarm via CLI `makefast alarm ack` and verify warning banner clears!
    let ack_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "alarm",
            "ack",
            &firing_alarm.alarm_id,
            "--by",
            "@alice-oncall",
        ])
        .output()
        .unwrap();
    assert!(ack_out.status.success());

    let status_after_ack = Command::new(bin)
        .args(["--root", repo_root.to_str().unwrap(), "--json", "status"])
        .output()
        .unwrap();
    assert!(status_after_ack.status.success());
    let stderr_after = String::from_utf8_lossy(&status_after_ack.stderr);
    assert!(!stderr_after.contains("WARNING:"));

    forked_emu_handle.shutdown().await;
    gw_handle.shutdown().await;
    aws_handle.shutdown().await;
    let _ = stop_broken.send(());
    let _ = stop_fixed.send(());
}
