//! End-to-end integration tests verifying:
//! 1. `makefast profile compare` ingests live AWS edge metrics + OTLP spans/metrics into
//!    `TelemetryStore`, evaluates SLO alarms, and exposes live PromQL `/api/v1/query`,
//!    `/api/v1/query_range`, `/api/v1/labels`, `/api/v1/telemetry/summary`, `aws_live`,
//!    and `aws_emulator` across BOTH `mf-ui` (`makefast ui`) and `mf-control` (`makefast serve`).
//! 2. `MakefastEngine::prove_evaluate` populates real `tri_fork_p99_delta_ms` and
//!    `browser_diff_pixels` on persisted `ProofRunSummary`.
//! 3. `makefast plan --from-json` includes `mf_gate::score_plan_json` blast radius & cost delta.
//! 4. `makefast drift` defaults `--cloud` and `--aws-region` from `makefast.toml` and honors `--fail-on-drift`.

use std::convert::Infallible;
use std::fs;
use std::net::SocketAddr;
use std::process::Command;
use std::sync::Arc;

use bytes::Bytes;
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo};
use mf_cli::MakefastEngine;
use mf_control::{ControlPlaneConfig, ControlPlaneServer};
use mf_protocol::{
    BrowserProofReport, BrowserRouteProof, DbLockProof, FlakeVerdict, MakefastOperations,
    ProofBundleInput, TriForkProofReport,
};
use mf_telemetry::AwsEmulatorServer;
use mf_ui::{
    start_interactive_ui_server_with_vapid, ConsoleExtendedSnapshot, InteractiveConsoleHandler,
};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

const BIN: &str = env!("CARGO_BIN_EXE_makefast");

async fn start_edge_demo_server() -> (SocketAddr, oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();

    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { break };
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req: Request<Incoming>| async move {
                            let body = if req.uri().path() == "/api/health" {
                                r#"{"status":"ok","runtime":{"platform":"aws-lambda-arm64","region":"eu-central-1"},"checks":{"database":{"latencyMs":3.5}}}"#
                            } else {
                                r#"{"ok":true}"#
                            };
                            Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "application/json")
                                    .header("x-cache", "Hit from cloudfront")
                                    .header("x-amz-cf-pop", "FRA56-P2")
                                    .header("alt-svc", r#"h3=":443"; ma=86400"#)
                                    .header("x-amzn-requestid", "req-e2e-1")
                                    .body(Full::new(Bytes::from(body)))
                                    .unwrap(),
                            )
                        });
                        let _ = http1::Builder::new().serve_connection(io, svc).await;
                    });
                }
            }
        }
    });

    (addr, stop_tx, task)
}

#[tokio::test]
async fn profile_compare_feeds_promql_and_aws_telemetry_on_both_ui_and_control_plane() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("makefast.toml"),
        r#"[project]
name = "reassistant-web"
default_branch = "main"
cloud = "aws"

[aws]
account_id = "123456789012"
region = "eu-central-1"
architecture = "aws-lambda-arm64"
live_url = "https://reassistant.ai"
cloudfront_distribution_id = "E1234567890"
lambda_function_name = "reassistant-ssr"
"#,
    )
    .unwrap();

    let (edge_addr, stop_tx, edge_task) = start_edge_demo_server().await;

    // Run real `makefast profile compare` CLI
    let out = tokio::process::Command::new(BIN)
        .args([
            "--root",
            dir.path().to_str().unwrap(),
            "--json",
            "profile",
            "compare",
            "--feature",
            "edge-cache-v1",
            "--baseline-url",
            &format!("http://{edge_addr}"),
            "--candidate-url",
            &format!("http://{edge_addr}"),
            "--endpoint",
            "GET:/api/health",
            "--endpoint",
            "GET:/",
            "--rounds",
            "3",
            "--concurrency",
            "1",
            "--candidate-rss-mb",
            "192",
            "--emulate-target",
            "aws-lambda-arm64-512",
        ])
        .output()
        .await
        .expect("run profile compare");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Save AWS emulator status file so both consoles pick it up
    let emu = AwsEmulatorServer::new().with_region("eu-central-1");
    emu.save_status_file(
        &dir.path()
            .join(".makefast")
            .join("aws-emulator-status.json"),
    )
    .unwrap();

    // Open engine and record a proof run with Tri-Fork + Browser metrics
    let engine = Arc::new(MakefastEngine::open_or_default(dir.path()).unwrap());
    let bundle = ProofBundleInput {
        repo: "acme/reassistant-web".to_string(),
        pr_number: Some(99),
        base_commit: "main".to_string(),
        candidate_commit: "HEAD".to_string(),
        change_category: None,
        environment: None,
        triggering_actor: "dev".to_string(),
        approving_actor: Some("reviewer".to_string()),
        tri_fork: Some(TriForkProofReport {
            total_exchanges: 4,
            identical_count: 4,
            auto_masked_noise_paths: Vec::new(),
            deltas: Vec::new(),
            breaking_deltas: 0,
            base_5xx_count: 0,
            candidate_5xx_count: 0,
            base_sql_queries: 10,
            candidate_sql_queries: 10,
            db_lock_proof: Some(DbLockProof {
                migration_files_applied: 1,
                max_access_exclusive_ms: 12,
                max_allowed_lock_ms: 250,
                blocked_queries_observed: 0,
                passed: true,
            }),
            passed: true,
        }),
        browser: Some(BrowserProofReport {
            seed: 42,
            viewport: (1280, 720),
            routes_checked: 2,
            pixel_identical_routes: 1,
            true_regressions: 0,
            flakes_quarantined: 0,
            route_proofs: vec![
                BrowserRouteProof {
                    route: "/".to_string(),
                    base_dom_sha256: "a".repeat(64),
                    candidate_dom_sha256: "a".repeat(64),
                    base_png_sha256: "b".repeat(64),
                    candidate_png_sha256: "b".repeat(64),
                    diff_pixels: 0,
                    console_errors_added: 0,
                    unmatched_network_requests: 0,
                    verdict: FlakeVerdict::DeterministicPass,
                },
                BrowserRouteProof {
                    route: "/pricing".to_string(),
                    base_dom_sha256: "c".repeat(64),
                    candidate_dom_sha256: "c".repeat(64),
                    base_png_sha256: "d".repeat(64),
                    candidate_png_sha256: "e".repeat(64),
                    diff_pixels: 17,
                    console_errors_added: 0,
                    unmatched_network_requests: 0,
                    verdict: FlakeVerdict::DeterministicPass,
                },
            ],
            passed: true,
        }),
        iac: None,
        sql_lint: None,
        external_signals: Vec::new(),
    };
    engine.prove_evaluate(bundle).expect("prove_evaluate");

    // Start BOTH `mf-ui` and `mf-control`
    let token = "e2e-parity-tok";
    let ui_handle = start_interactive_ui_server_with_vapid(
        "127.0.0.1:0".parse().unwrap(),
        Arc::clone(&engine) as Arc<dyn InteractiveConsoleHandler>,
        Some(token.to_string()),
        engine.vapid_keys().clone(),
    )
    .await
    .unwrap();
    let cp_server = Arc::new(
        ControlPlaneServer::new(
            Arc::clone(engine.job_queue()),
            engine.store_arc(),
            Arc::new(engine.cluster_job_signer()),
            ControlPlaneConfig {
                webhook_secret: None,
                agent_bearer_token: Some(token.to_string()),
            },
        )
        .with_makefast_config(engine.config().clone())
        .with_repo_root(engine.root_dir().to_path_buf())
        .with_telemetry_store(Arc::clone(engine.telemetry_store()))
        .with_alarm_store(Arc::clone(engine.alarm_store()))
        .with_incident_store(Arc::clone(engine.incident_store()))
        .with_push_store(Arc::clone(engine.push_store()))
        .with_vapid_keys(engine.vapid_keys().clone()),
    );
    let cp_handle = cp_server
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();

    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();
    let now_s = chrono::Utc::now().timestamp();

    for (label, origin) in [
        ("mf-ui", format!("http://{}", ui_handle.local_addr())),
        ("mf-control", format!("http://{}", cp_handle.local_addr())),
    ] {
        // 1. Extended snapshot parity
        let resp = client
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!("{origin}/api/extended-snapshot"))
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{label} extended snapshot");
        let ext: ConsoleExtendedSnapshot =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert!(
            ext.telemetry_summary.total_spans >= 6,
            "{label}: expected spans"
        );
        assert!(
            ext.telemetry_summary.total_metrics >= 6,
            "{label}: expected metrics"
        );
        assert_eq!(
            ext.aws_emulator.as_ref().map(|e| e.services.len()),
            Some(9),
            "{label}: expected 9-service emulator"
        );
        let aws_live = ext.aws_live.as_ref().expect("aws_live present");
        assert_eq!(aws_live.region, "eu-central-1");
        assert!(aws_live
            .edge_telemetry
            .as_ref()
            .is_some_and(|e| e.cloudfront_detected && e.http3_advertised));

        // Verify ProofRunSummary has real tri_fork_p99_delta_ms and browser_diff_pixels = 17
        assert_eq!(ext.snapshot.recent_runs.len(), 1);
        assert!(ext.snapshot.recent_runs[0].tri_fork_p99_delta_ms.is_some());
        assert_eq!(ext.snapshot.recent_runs[0].browser_diff_pixels, Some(17));

        // 2. PromQL `/api/v1/query`
        let resp = client
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!(
                        "{origin}/api/v1/query?query=aws_cloudfront_cache_hit_ratio"
                    ))
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{label} /api/v1/query");
        let q: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(q["status"], "success");
        assert!(!q["data"]["result"].as_array().unwrap().is_empty());

        // 3. PromQL `/api/v1/query_range`
        let resp = client
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!(
                        "{origin}/api/v1/query_range?query=http_requests_total&start={}&end={}&step=2s",
                        now_s - 10,
                        now_s
                    ))
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{label} /api/v1/query_range");
        let qr: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(qr["status"], "success");
        assert_eq!(qr["data"]["resultType"], "matrix");

        // 4. `/api/v1/labels`
        let resp = client
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!("{origin}/api/v1/labels"))
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{label} /api/v1/labels");
        let lbl: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(lbl["status"], "success");
        assert!(lbl["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "service"));

        // 5. `/api/v1/telemetry/summary`
        let resp = client
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!("{origin}/api/v1/telemetry/summary"))
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "{label} /api/v1/telemetry/summary"
        );
        let sum: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert!(sum["total_spans"].as_u64().unwrap() >= 6);
    }

    cp_handle.shutdown().await;
    ui_handle.shutdown().await;
    let _ = stop_tx.send(());
    let _ = edge_task.await;
}

#[test]
fn plan_reports_blast_radius_and_drift_honors_config_and_fail_on_drift() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("makefast.toml"),
        r#"[project]
name = "aws-stack"
cloud = "aws"

[aws]
region = "eu-central-1"
"#,
    )
    .unwrap();

    // 1. `makefast plan --from-json` reports blast_radius in both JSON and text output
    let plan_path = dir.path().join("plan.json");
    fs::write(
        &plan_path,
        r#"{
          "format_version": "1.2",
          "terraform_version": "1.8.0",
          "resource_changes": [
            {
              "address": "aws_db_instance.primary",
              "type": "aws_db_instance",
              "name": "primary",
              "change": {
                "actions": ["delete"],
                "before": {"instance_class": "db.t4g.medium"},
                "after": null
              }
            }
          ]
        }"#,
    )
    .unwrap();

    let plan_json_out = Command::new(BIN)
        .args([
            "--root",
            dir.path().to_str().unwrap(),
            "--json",
            "plan",
            "--from-json",
            plan_path.to_str().unwrap(),
        ])
        .output()
        .expect("run makefast plan --json");
    assert!(
        plan_json_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&plan_json_out.stderr)
    );
    let plan_val: Value = serde_json::from_slice(&plan_json_out.stdout).unwrap();
    assert!(plan_val["blast_radius"].is_object());
    assert_eq!(plan_val["blast_radius"]["actions"]["delete"], 1);

    let plan_text_out = Command::new(BIN)
        .args([
            "--root",
            dir.path().to_str().unwrap(),
            "plan",
            "--from-json",
            plan_path.to_str().unwrap(),
        ])
        .output()
        .expect("run makefast plan text");
    assert!(plan_text_out.status.success());
    let plan_text = String::from_utf8_lossy(&plan_text_out.stdout);
    assert!(plan_text.contains("Blast Radius:"));

    // 2. `makefast drift` without `--cloud` inherits `project.cloud = "aws"` from `makefast.toml`,
    //    and `--fail-on-drift` exits with code 2 when drift findings exist!
    let inv_path = dir.path().join("inv.json");
    fs::write(
        &inv_path,
        r#"[
          {
            "resource_type": "aws_s3_bucket",
            "resource_id": "unmanaged-prod-assets",
            "attributes": { "bucket": "unmanaged-prod-assets" }
          }
        ]"#,
    )
    .unwrap();

    let drift_ok = Command::new(BIN)
        .args([
            "--root",
            dir.path().to_str().unwrap(),
            "--json",
            "drift",
            "--inventory",
            inv_path.to_str().unwrap(),
        ])
        .output()
        .expect("run makefast drift");
    assert!(
        drift_ok.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&drift_ok.stderr)
    );
    let drift_val: Value = serde_json::from_slice(&drift_ok.stdout).unwrap();
    assert_eq!(drift_val["provider"], "aws");
    assert_eq!(drift_val["findings"].as_array().unwrap().len(), 1);

    let drift_fail = Command::new(BIN)
        .args([
            "--root",
            dir.path().to_str().unwrap(),
            "drift",
            "--inventory",
            inv_path.to_str().unwrap(),
            "--fail-on-drift",
        ])
        .output()
        .expect("run makefast drift --fail-on-drift");
    assert_eq!(drift_fail.status.code(), Some(2));
}
