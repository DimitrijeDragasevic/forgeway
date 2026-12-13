//! Differential & E2E integration tests for `makefast profile` (`hardware`, `compare`, `list`)
//! and `feature_profiles` exposure across `mf-ui` (`/api/extended-snapshot`, `/api/v1/profiles`)
//! and `mf-control` (`/api/extended-snapshot`, `/api/v1/profiles`).

use std::convert::Infallible;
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
use mf_protocol::{FeatureComparisonProfile, HostHardwareProfile};
use mf_ui::{
    start_interactive_ui_server_with_vapid, ConsoleExtendedSnapshot, InteractiveConsoleHandler,
};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_makefast")
}

async fn start_demo_service(
    version: &'static str,
) -> (SocketAddr, oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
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
                            let body = match req.uri().path() {
                                "/health" => format!(r#"{{"status":"ok","version":"{version}"}}"#),
                                "/api/items" => format!(
                                    r#"{{"items":["a","b"],"version":"{version}","cached":true}}"#
                                ),
                                _ => r#"{"error":"not_found"}"#.to_string(),
                            };
                            Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "application/json")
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

#[test]
fn profile_hardware_differential_json_vs_text_output() {
    let dir = tempfile::tempdir().unwrap();

    let json_out = Command::new(bin_path())
        .args([
            "--root",
            dir.path().to_str().unwrap(),
            "--json",
            "profile",
            "hardware",
        ])
        .output()
        .expect("run profile hardware --json");
    assert!(
        json_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    let hw: HostHardwareProfile =
        serde_json::from_slice(&json_out.stdout).expect("parse HostHardwareProfile JSON");
    assert!(hw.physical_cores >= 1);
    assert!(hw.compute_power_index > 0.0 && hw.compute_power_index.is_finite());

    let text_out = Command::new(bin_path())
        .args([
            "--root",
            dir.path().to_str().unwrap(),
            "profile",
            "hardware",
        ])
        .output()
        .expect("run profile hardware text");
    assert!(text_out.status.success());
    let text = String::from_utf8_lossy(&text_out.stdout);
    assert!(text.contains(&hw.hostname), "text missing hostname: {text}");
    assert!(
        text.contains(&hw.cpu_model),
        "text missing cpu_model: {text}"
    );
    assert!(
        text.contains(&hw.machine_tier),
        "text missing machine_tier: {text}"
    );
}

#[tokio::test]
async fn profile_compare_cli_persists_signs_receipt_and_surfaces_in_ui_and_control_plane() {
    let dir = tempfile::tempdir().unwrap();
    let out_file = dir.path().join("profile-out.json");

    let (base_addr, base_stop, base_task) = start_demo_service("v1").await;
    let (cand_addr, cand_stop, cand_task) = start_demo_service("v2").await;

    let compare_out = tokio::process::Command::new(bin_path())
        .args([
            "--root",
            dir.path().to_str().unwrap(),
            "--json",
            "profile",
            "compare",
            "--app",
            "billing-service",
            "--feature",
            "fast-cache",
            "--baseline-ref",
            "main",
            "--candidate-ref",
            "feat/fast-cache",
            "--baseline-url",
            &format!("http://{base_addr}"),
            "--candidate-url",
            &format!("http://{cand_addr}"),
            "--endpoint",
            "GET:/health",
            "--endpoint",
            "GET:/api/items",
            "--rounds",
            "4",
            "--concurrency",
            "2",
            "--baseline-build-cmd",
            "echo build-v1",
            "--candidate-build-cmd",
            "echo build-v2",
            "--baseline-rss-mb",
            "120",
            "--candidate-rss-mb",
            "128",
            "--fork-ms",
            "11",
            "--ci-step",
            "cargo-test:passed:840",
            "--ci-step",
            "clippy:passed:420",
            "--emulate-target",
            "aws-fargate-nano",
            "--emulation-mode",
            "process-heap-and-thread-cap",
            "--out",
            out_file.to_str().unwrap(),
        ])
        .output()
        .await
        .expect("run makefast profile compare");

    assert!(
        compare_out.status.success(),
        "profile compare failed: {}",
        String::from_utf8_lossy(&compare_out.stderr)
    );

    let profile: FeatureComparisonProfile =
        serde_json::from_slice(&compare_out.stdout).expect("parse FeatureComparisonProfile");
    assert_eq!(profile.app_name, "billing-service");
    assert_eq!(profile.feature_name, "fast-cache");
    assert_eq!(profile.fork_latency_ms, Some(11));
    assert_eq!(profile.baseline_workload.total_requests, 8);
    assert_eq!(profile.candidate_workload.total_requests, 8);
    assert_eq!(profile.recommendations.len(), 4);
    for rec in &profile.recommendations {
        assert!(rec.compute_vcpus >= 1);
        assert!(rec.replicas >= 1);
        assert!(rec.compute_ram_gib > 0.0);
        assert!(rec.headroom_pct >= 0.0 && rec.headroom_pct <= 100.0);
    }
    let emulated = profile
        .emulated_target
        .as_ref()
        .expect("emulated_target must be recorded");
    assert_eq!(emulated.preset_name, "aws-fargate-nano");
    assert_eq!(emulated.target_ram_mb, 512);
    assert_eq!(emulated.enforcement_mode, "process-heap-and-thread-cap");
    assert!(!emulated.enforced);
    assert!(emulated.oom_safe);
    assert!((emulated.memory_utilization_pct - 25.0).abs() < 0.1);
    assert_eq!(profile.ci_steps.len(), 2);
    assert!(profile.receipt_id.is_some());
    assert!(profile.receipt_verified);
    assert_eq!(profile.delta.verdict, "ship_ready");
    assert!(out_file.is_file());

    // Differential check: `makefast profile list --json` vs human text `makefast profile list`
    let list_json_out = tokio::process::Command::new(bin_path())
        .args([
            "--root",
            dir.path().to_str().unwrap(),
            "--json",
            "profile",
            "list",
        ])
        .output()
        .await
        .unwrap();
    assert!(list_json_out.status.success());
    let listed: Vec<FeatureComparisonProfile> =
        serde_json::from_slice(&list_json_out.stdout).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].profile_id, profile.profile_id);

    let list_text_out = tokio::process::Command::new(bin_path())
        .args(["--root", dir.path().to_str().unwrap(), "profile", "list"])
        .output()
        .await
        .unwrap();
    assert!(list_text_out.status.success());
    let list_text = String::from_utf8_lossy(&list_text_out.stdout);
    assert!(list_text.contains(&profile.profile_id));
    assert!(list_text.contains("billing-service"));
    assert!(list_text.contains("ship_ready"));

    // Verify `mf-ui` `/api/extended-snapshot` & `/api/v1/profiles` expose the persisted profile
    let engine = Arc::new(MakefastEngine::open_or_default(dir.path()).unwrap());
    let ui_server = start_interactive_ui_server_with_vapid(
        "127.0.0.1:0".parse().unwrap(),
        Arc::clone(&engine) as Arc<dyn InteractiveConsoleHandler>,
        Some("prof-tok".to_string()),
        engine.vapid_keys().clone(),
    )
    .await
    .unwrap();
    let ui_addr = ui_server.local_addr();

    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();
    let ui_ext_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("http://{ui_addr}/api/extended-snapshot"))
                .header(header::AUTHORIZATION, "Bearer prof-tok")
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ui_ext_resp.status(), StatusCode::OK);
    let ui_ext_bytes = ui_ext_resp.into_body().collect().await.unwrap().to_bytes();
    let ui_ext: ConsoleExtendedSnapshot = serde_json::from_slice(&ui_ext_bytes).unwrap();
    assert_eq!(ui_ext.feature_profiles.len(), 1);
    assert_eq!(ui_ext.feature_profiles[0].profile_id, profile.profile_id);

    let ui_prof_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("http://{ui_addr}/api/v1/profiles"))
                .header(header::AUTHORIZATION, "Bearer prof-tok")
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ui_prof_resp.status(), StatusCode::OK);
    let ui_prof_json: Value =
        serde_json::from_slice(&ui_prof_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(
        ui_prof_json["profiles"][0]["profile_id"],
        profile.profile_id
    );

    // Verify `mf-control` `/api/extended-snapshot` & `/api/v1/profiles` also expose the persisted profile!
    let cp = Arc::new(
        ControlPlaneServer::new(
            Arc::clone(engine.job_queue()),
            engine.store_arc(),
            Arc::new(engine.cluster_job_signer()),
            ControlPlaneConfig::default(),
        )
        .with_telemetry_store(Arc::clone(engine.telemetry_store())),
    );
    let cp_handle = cp
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let cp_addr = cp_handle.local_addr();

    let cp_ext_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("http://{cp_addr}/api/extended-snapshot"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cp_ext_resp.status(), StatusCode::OK);
    let cp_ext: ConsoleExtendedSnapshot =
        serde_json::from_slice(&cp_ext_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(cp_ext.feature_profiles.len(), 1);
    assert_eq!(cp_ext.feature_profiles[0].profile_id, profile.profile_id);

    let cp_prof_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("http://{cp_addr}/api/v1/profiles"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cp_prof_resp.status(), StatusCode::OK);
    let cp_prof_json: Value =
        serde_json::from_slice(&cp_prof_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(
        cp_prof_json["profiles"][0]["profile_id"],
        profile.profile_id
    );

    cp_handle.shutdown().await;
    ui_server.shutdown().await;
    let _ = base_stop.send(());
    let _ = cand_stop.send(());
    let _ = base_task.await;
    let _ = cand_task.await;
}

#[test]
fn profile_sandbox_run_applies_target_caps_and_supports_lima_dry_run() {
    let dir = tempfile::tempdir().unwrap();

    // 1. Live native execution prints capped NODE_OPTIONS & UV_THREADPOOL_SIZE
    let live_out = Command::new(bin_path())
        .args([
            "--root",
            dir.path().to_str().unwrap(),
            "profile",
            "sandbox-run",
            "--target",
            "aws-fargate-nano",
            "--",
            "sh",
            "-c",
            "echo NODE_OPTIONS=$NODE_OPTIONS UV=$UV_THREADPOOL_SIZE",
        ])
        .output()
        .expect("run profile sandbox-run");
    assert!(
        live_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&live_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&live_out.stdout);
    assert!(
        stdout.contains("--max-old-space-size=384"),
        "expected capped Node heap in stdout: {stdout}"
    );
    assert!(
        stdout.contains("UV=1"),
        "expected UV_THREADPOOL_SIZE=1 in stdout: {stdout}"
    );

    // 2. JSON execution measures timing and returns emulated_target envelope
    let json_out = Command::new(bin_path())
        .args([
            "--root",
            dir.path().to_str().unwrap(),
            "--json",
            "profile",
            "sandbox-run",
            "--target",
            "vercel-fn-512",
            "--",
            "echo",
            "ok",
        ])
        .output()
        .expect("run profile sandbox-run --json");
    assert!(
        json_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&json_out.stdout).expect("parse sandbox-run JSON");
    assert_eq!(parsed["plan"]["preset_name"], "vercel-fn-512");
    assert_eq!(parsed["emulated_target"]["target_ram_mb"], 512);
    assert_eq!(parsed["timing"]["succeeded"], true);

    // 3. Lima VM dry-run emits limactl + systemd-run cgroup v2 command plan
    let lima_out = Command::new(bin_path())
        .args([
            "--root",
            dir.path().to_str().unwrap(),
            "--json",
            "profile",
            "sandbox-run",
            "--target",
            "aws-t4g-micro",
            "--lima-vm",
            "makefast-linux",
            "--dry-run",
            "--",
            "node",
            "server.js",
        ])
        .output()
        .expect("run profile sandbox-run --lima-vm --dry-run");
    assert!(lima_out.status.success());
    let lima_plan: Value = serde_json::from_slice(&lima_out.stdout).expect("parse lima plan");
    assert_eq!(lima_plan["program"], "limactl");
    assert_eq!(lima_plan["enforcement_mode"], "lima-vm-cgroup-v2");
    let args = lima_plan["args"].as_array().unwrap();
    assert!(args.iter().any(|v| v == "CPUQuota=100%"));
    assert!(args.iter().any(|v| v == "MemoryMax=1024M"));
}

#[tokio::test]
async fn extended_snapshot_and_replays_api_surface_fork_topology_and_replay_sessions() {
    use mf_cli::{persist_replay_corpus_in_state_dir, MakefastEngine};
    use mf_protocol::{
        ForkObjectKind, ForkSpec, HttpMessage, MakefastOperations, OutboundCall, RecordedExchange,
        ReplayCorpus, StorageBackendPreference,
    };
    use mf_ui::{start_interactive_ui_server_with_vapid, InteractiveConsoleHandler, VapidKeyPair};
    use std::collections::BTreeMap;

    let dir = tempfile::tempdir().unwrap();
    let src_dir = dir.path().join("golden");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::write(src_dir.join("seed.txt"), "hello-fork").unwrap();
    std::fs::write(
        dir.path().join("makefast.toml"),
        "[project]\nname = \"orders-core\"\n\n[[app.services]]\nname = \"orders-api\"\ndockerfile = \"Dockerfile\"\n\n[[app.databases]]\nname = \"orders-pg\"\nengine = \"postgres\"\nimage = \"postgres:16\"\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("Dockerfile"), "FROM scratch\n").unwrap();

    let engine = Arc::new(MakefastEngine::open_or_default(dir.path()).unwrap());
    let fork = engine
        .fork_create(ForkSpec {
            fork_id: "fork-pr-42".to_string(),
            source_dir: src_dir.to_string_lossy().to_string(),
            target_root: dir.path().join("forks").to_string_lossy().to_string(),
            backend: StorageBackendPreference::Auto,
            mask_pii: false,
            mask_salt: "salt".to_string(),
            virtual_time_offset_sec: 0,
            db_port: Some(15432),
            egress_stub_endpoint: Some("127.0.0.1:19080".to_string()),
        })
        .unwrap();
    assert_eq!(fork.fork_id, "fork-pr-42");

    let corpus = ReplayCorpus {
        corpus_id: "orders-smoke".to_string(),
        created_at_utc: "2026-12-10T12:00:00Z".to_string(),
        pii_scrubbed: true,
        exchanges: vec![RecordedExchange {
            exchange_id: "ex-01".to_string(),
            recorded_at_utc: "2026-12-10T12:00:00.100Z".to_string(),
            inbound_request: HttpMessage {
                method: Some("POST".to_string()),
                path: Some("/v1/orders".to_string()),
                status: None,
                headers: BTreeMap::new(),
                body_utf8: r#"{"sku":"pro"}"#.to_string(),
            },
            recorded_response: HttpMessage {
                method: None,
                path: None,
                status: Some(201),
                headers: BTreeMap::new(),
                body_utf8: r#"{"order_id":"ord-1"}"#.to_string(),
            },
            outbound_calls: vec![OutboundCall {
                target_origin: "https://api.stripe.test".to_string(),
                method: "POST".to_string(),
                path_and_query: "/v1/payment_intents".to_string(),
                request_body_sha256: "e3b0c442".to_string(),
                status: 200,
                response_headers: BTreeMap::new(),
                response_body_utf8: r#"{"status":"succeeded"}"#.to_string(),
            }],
            sql_query_count: Some(2),
        }],
    };
    persist_replay_corpus_in_state_dir(engine.state_dir(), &corpus).unwrap();

    let ext = engine.extended_snapshot().unwrap();
    let topo = ext.fork_topology.expect("fork_topology must be populated");
    assert!(topo
        .nodes
        .iter()
        .any(|n| n.kind == ForkObjectKind::SourceSnapshot));
    assert!(topo
        .nodes
        .iter()
        .any(|n| n.kind == ForkObjectKind::CowVolume && n.name == "fork-pr-42"));
    assert!(topo
        .nodes
        .iter()
        .any(|n| n.kind == ForkObjectKind::Service && n.name == "orders-api"));
    assert!(topo
        .nodes
        .iter()
        .any(|n| n.kind == ForkObjectKind::Database && n.name == "orders-pg:15432"));
    assert!(topo
        .nodes
        .iter()
        .any(|n| n.kind == ForkObjectKind::EgressSeal));
    assert!(topo.edges.len() >= 4);

    assert!(!ext.replay_sessions.is_empty());
    let sess = &ext.replay_sessions[0];
    assert_eq!(sess.source, "replay_corpus");
    assert!(sess
        .hops
        .iter()
        .any(|h| h.protocol == "HTTP" && h.route == "/v1/orders"));
    assert!(sess
        .hops
        .iter()
        .any(|h| h.protocol == "SQL" && h.sql_queries == 2));
    assert!(sess.hops.iter().any(|h| h.protocol == "EGRESS"));

    // Verify HTTP /api/v1/replays serves the sessions with Bearer auth
    let tok = "replays-test-token";
    let ui_srv = start_interactive_ui_server_with_vapid(
        "127.0.0.1:0".parse().unwrap(),
        Arc::clone(&engine) as Arc<dyn InteractiveConsoleHandler>,
        Some(tok.to_string()),
        VapidKeyPair::generate(),
    )
    .await
    .unwrap();
    let addr = ui_srv.local_addr();
    let client: hyper_util::client::legacy::Client<_, Full<Bytes>> =
        hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
            .build_http();

    let unauth_req = Request::builder()
        .method(Method::GET)
        .uri(format!("http://{addr}/api/v1/replays"))
        .body(Full::new(Bytes::new()))
        .unwrap();
    let unauth_res = client.request(unauth_req).await.unwrap();
    assert_eq!(unauth_res.status(), StatusCode::UNAUTHORIZED);

    let auth_req = Request::builder()
        .method(Method::GET)
        .uri(format!("http://{addr}/api/v1/replays"))
        .header("Authorization", format!("Bearer {tok}"))
        .body(Full::new(Bytes::new()))
        .unwrap();
    let auth_res = client.request(auth_req).await.unwrap();
    assert_eq!(auth_res.status(), StatusCode::OK);
    let body = auth_res.into_body().collect().await.unwrap().to_bytes();
    let json_val: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json_val["sessions"].as_array().unwrap().len(), 1);

    ui_srv.shutdown().await;
}

#[tokio::test]
async fn test_source_lookup_fork_test_replay_pr_approvals_and_enriched_hops_across_ui_and_control()
{
    use mf_cli::{persist_replay_corpus_in_state_dir, MakefastEngine};
    use mf_protocol::{
        sha256_hex, ForkSpec, HttpMessage, MakefastOperations, OutboundCall, RecordedExchange,
        ReplayCorpus, StorageBackendPreference, TestReplayRequest, TestReplayResult,
        TestSourceInspection,
    };
    use mf_ui::{
        start_interactive_ui_server_with_vapid, ApprovePrRequest, InteractiveConsoleHandler,
        VapidKeyPair,
    };
    use std::collections::BTreeMap;

    let dir = tempfile::tempdir().unwrap();
    let src_dir = dir.path().join("golden");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::write(
        src_dir.join("customers.json"),
        r#"{"email":"alice@corp.test","api_key":"sk_live_1234567890abcdef"}"#,
    )
    .unwrap();

    std::fs::write(
        dir.path().join("makefast.toml"),
        "[project]\nname = \"orders-core\"\n\n[fork]\nmask_pii = true\n\n[[app.services]]\nname = \"orders-api\"\ndockerfile = \"Dockerfile\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("Dockerfile"),
        "FROM rust:1.85-slim\nWORKDIR /app\nCMD [\"./orders-api\"]\n",
    )
    .unwrap();

    let mig_dir = dir.path().join("migrations");
    std::fs::create_dir_all(&mig_dir).unwrap();
    std::fs::write(
        mig_dir.join("001_orders_index.sql"),
        "SET LOCAL lock_timeout = '1500ms';\nCREATE INDEX CONCURRENTLY idx_orders_sku ON orders (sku);\n",
    )
    .unwrap();

    let tests_dir = dir.path().join("tests");
    std::fs::create_dir_all(&tests_dir).unwrap();
    let mut padding_lines = String::new();
    for i in 1..=15 {
        padding_lines.push_str(&format!("// header line {i}\n"));
    }
    padding_lines.push_str(
        "#[test]\nfn verify_order_totals() {\n    let subtotal = 40;\n    let tax = 2;\n    assert_eq!(subtotal + tax, 42);\n}\n",
    );
    std::fs::write(tests_dir.join("checkout_replay_test.rs"), &padding_lines).unwrap();

    let engine = Arc::new(MakefastEngine::open_or_default(dir.path()).unwrap());
    let fork = engine
        .fork_create(ForkSpec {
            fork_id: "fork-pr-77".to_string(),
            source_dir: src_dir.to_string_lossy().to_string(),
            target_root: dir.path().join("forks").to_string_lossy().to_string(),
            backend: StorageBackendPreference::Auto,
            mask_pii: true,
            mask_salt: "test-salt".to_string(),
            virtual_time_offset_sec: 0,
            db_port: Some(16432),
            egress_stub_endpoint: Some("127.0.0.1:19599".to_string()),
        })
        .unwrap();
    assert!(fork.network_sealed);

    let req_body = r#"{"sku":"enterprise-annual","seats":25}"#;
    let mut req_headers = BTreeMap::new();
    req_headers.insert("content-type".to_string(), "application/json".to_string());
    req_headers.insert("x-correlation-id".to_string(), "corr-77".to_string());
    req_headers.insert("__mf_internal_marker".to_string(), "hidden".to_string());
    req_headers.insert(
        "x-sql-statement".to_string(),
        "INSERT INTO orders (sku, seats) VALUES ($1, $2)".to_string(),
    );

    let mut resp_headers = BTreeMap::new();
    resp_headers.insert("x-order-region".to_string(), "us-east-1".to_string());

    let mut egress_resp_headers = BTreeMap::new();
    egress_resp_headers.insert("stripe-request-id".to_string(), "req_stripe_77".to_string());

    let corpus = ReplayCorpus {
        corpus_id: "orders-e2e".to_string(),
        created_at_utc: "2026-12-11T10:00:00Z".to_string(),
        pii_scrubbed: true,
        exchanges: vec![RecordedExchange {
            exchange_id: "ex-77".to_string(),
            recorded_at_utc: "2026-12-11T10:00:00.050Z".to_string(),
            inbound_request: HttpMessage {
                method: Some("POST".to_string()),
                path: Some("/v1/orders".to_string()),
                status: None,
                headers: req_headers,
                body_utf8: req_body.to_string(),
            },
            recorded_response: HttpMessage {
                method: None,
                path: None,
                status: Some(201),
                headers: resp_headers,
                body_utf8: r#"{"order_id":"ord-77"}"#.to_string(),
            },
            outbound_calls: vec![OutboundCall {
                target_origin: "https://api.stripe.test".to_string(),
                method: "POST".to_string(),
                path_and_query: "/v1/payment_intents".to_string(),
                request_body_sha256: "f00dbabe12345678".to_string(),
                status: 200,
                response_headers: egress_resp_headers,
                response_body_utf8: r#"{"status":"succeeded"}"#.to_string(),
            }],
            sql_query_count: Some(2),
        }],
    };
    persist_replay_corpus_in_state_dir(engine.state_dir(), &corpus).unwrap();

    // 1. Verify enriched ReplayFlowHop headers, __mf_ filtering, payload_sha256, and sql_statement
    let snap0 = engine.extended_snapshot().unwrap();
    assert_eq!(snap0.replay_sessions.len(), 1);
    let sess = &snap0.replay_sessions[0];
    let http_hop = &sess.hops[0];
    assert_eq!(
        http_hop
            .request_headers
            .get("content-type")
            .map(String::as_str),
        Some("application/json")
    );
    assert_eq!(
        http_hop
            .request_headers
            .get("x-correlation-id")
            .map(String::as_str),
        Some("corr-77")
    );
    assert!(!http_hop
        .request_headers
        .contains_key("__mf_internal_marker"));
    assert_eq!(
        http_hop
            .response_headers
            .get("x-order-region")
            .map(String::as_str),
        Some("us-east-1")
    );
    assert_eq!(
        http_hop.payload_sha256.as_deref(),
        Some(&sha256_hex(req_body.as_bytes())[..16])
    );
    let sql_hop = &sess.hops[1];
    assert_eq!(sql_hop.protocol, "SQL");
    assert_eq!(
        sql_hop.sql_statement.as_deref(),
        Some("INSERT INTO orders (sku, seats) VALUES ($1, $2)")
    );
    let egress_hop = &sess.hops[2];
    assert_eq!(egress_hop.protocol, "EGRESS");
    assert_eq!(
        egress_hop.payload_sha256.as_deref(),
        Some("f00dbabe12345678")
    );
    assert_eq!(
        egress_hop
            .response_headers
            .get("stripe-request-id")
            .map(String::as_str),
        Some("req_stripe_77")
    );

    // Spin up both mf-ui and mf-control to verify full endpoint parity
    let tok = "tests-replay-token";
    let ui_srv = start_interactive_ui_server_with_vapid(
        "127.0.0.1:0".parse().unwrap(),
        Arc::clone(&engine) as Arc<dyn InteractiveConsoleHandler>,
        Some(tok.to_string()),
        VapidKeyPair::generate(),
    )
    .await
    .unwrap();
    let ui_addr = ui_srv.local_addr();

    let cp_srv = Arc::new(
        ControlPlaneServer::new(
            Arc::clone(engine.job_queue()),
            engine.store_arc(),
            Arc::new(engine.cluster_job_signer()),
            ControlPlaneConfig {
                webhook_secret: None,
                agent_bearer_token: Some(tok.to_string()),
            },
        )
        .with_allow_unauthenticated_loopback(false)
        .with_makefast_config(engine.config().clone())
        .with_repo_root(dir.path().to_path_buf())
        .with_telemetry_store(Arc::clone(engine.telemetry_store())),
    );
    let cp_handle = cp_srv
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let cp_addr = cp_handle.local_addr();

    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();

    for server_addr in [ui_addr, cp_addr] {
        // Unauthorized GET /api/v1/tests/source must return 401
        let unauth = client
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!(
                        "http://{server_addr}/api/v1/tests/source?test_id=sql_lock_lint"
                    ))
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        // 2a. SQL lock lint source lookup -> migrations/001_orders_index.sql
        let sql_src_res = client
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!(
                        "http://{server_addr}/api/v1/tests/source?test_id=sql_lock_lint&test_name=SQL+Lock+Lint"
                    ))
                    .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sql_src_res.status(), StatusCode::OK);
        let sql_src: TestSourceInspection =
            serde_json::from_slice(&sql_src_res.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(sql_src.file_path, "migrations/001_orders_index.sql");
        assert_eq!(sql_src.language, "sql");
        assert_eq!(sql_src.start_line, 1);
        assert!(sql_src.source_code.contains("CREATE INDEX CONCURRENTLY"));
        assert!(sql_src.cli_command.starts_with("makefast sql-lint"));

        // 2b. Named function lookup -> tests/checkout_replay_test.rs with exact 1-based start_line
        let fn_src_res = client
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!(
                        "http://{server_addr}/api/v1/tests/source?test_id=verify_order_totals&test_name=verify_order_totals"
                    ))
                    .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(fn_src_res.status(), StatusCode::OK);
        let fn_src: TestSourceInspection =
            serde_json::from_slice(&fn_src_res.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(fn_src.file_path, "tests/checkout_replay_test.rs");
        assert_eq!(fn_src.language, "rust");
        assert!(fn_src.start_line >= 1);
        assert!(fn_src.source_code.contains("fn verify_order_totals()"));
        assert!(fn_src.cli_command.starts_with("makefast "));

        // 2c. POST /api/v1/tests/replay with cross-origin Origin must be rejected (403 CSRF)
        let csrf_res = client
            .request(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("http://{server_addr}/api/v1/tests/replay"))
                    .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::ORIGIN, "https://attacker.evil.example")
                    .body(Full::new(Bytes::from_static(
                        br#"{"test_id":"trifork_replay","test_name":"Tri-Fork Replay"}"#,
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(csrf_res.status(), StatusCode::FORBIDDEN);

        // 2d. POST /api/v1/tests/replay against real fork + replay corpus + safe SQL migration -> PASS
        let replay_payload = serde_json::to_vec(&TestReplayRequest {
            test_id: "trifork_replay".to_string(),
            test_name: "Tri-Fork Order Replay".to_string(),
            fork_id: Some("fork-pr-77".to_string()),
            session_id: Some("replay-orders-e2e".to_string()),
        })
        .unwrap();
        let replay_res = client
            .request(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("http://{server_addr}/api/v1/tests/replay"))
                    .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::ORIGIN, format!("http://{server_addr}"))
                    .body(Full::new(Bytes::from(replay_payload)))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(replay_res.status(), StatusCode::OK);
        let replay_out: TestReplayResult =
            serde_json::from_slice(&replay_res.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert!(
            replay_out.passed,
            "expected clean replay to pass: {}",
            replay_out.output_log
        );
        assert_eq!(replay_out.fork_id.as_deref(), Some("fork-pr-77"));
        assert_eq!(replay_out.session_id.as_deref(), Some("replay-orders-e2e"));
        assert!(replay_out.duration_ms >= 0.0 && replay_out.duration_ms.is_finite());
        assert!(replay_out
            .assertions
            .iter()
            .any(|a| a.check == "cow_fork_filesystem" && a.passed));
        assert!(replay_out
            .assertions
            .iter()
            .any(|a| a.check == "egress_network_seal" && a.passed));
        assert!(replay_out
            .assertions
            .iter()
            .any(|a| a.check == "replay_sql_and_payload_sha256" && a.passed));
        assert!(replay_out
            .assertions
            .iter()
            .any(|a| a.check == "sql_migration_lock_lint"
                && a.passed
                && a.detail.contains("0 hazards")));
    }

    // Verify signed Console audit entry recorded for `test.replay`
    let audit_entries = engine.audit_store().list_entries(20).unwrap();
    let replay_audit = audit_entries
        .iter()
        .find(|e| e.action == "test.replay" && e.target == "trifork_replay")
        .expect("test.replay audit entry must be recorded");
    assert!(replay_audit.allowed);
    assert!(engine
        .audit_verify(replay_audit, &engine.public_key_hex())
        .unwrap());

    // 3. Introduce a lock-hazardous SQL migration into the fork's/root migrations dir and prove replay FAILS!
    std::fs::write(
        mig_dir.join("002_unsafe_blocking_index.sql"),
        "CREATE INDEX idx_orders_blocking ON orders (customer_id);\n",
    )
    .unwrap();
    let bad_replay = engine
        .replay_test(TestReplayRequest {
            test_id: "sql_lock_lint".to_string(),
            test_name: "Zero-Downtime SQL Lint".to_string(),
            fork_id: Some("fork-pr-77".to_string()),
            session_id: None,
        })
        .unwrap();
    assert!(!bad_replay.passed, "lock hazard must fail replay_test");
    let sql_assertion = bad_replay
        .assertions
        .iter()
        .find(|a| a.check == "sql_migration_lock_lint")
        .expect("sql_migration_lock_lint assertion present");
    assert!(!sql_assertion.passed);
    assert!(
        sql_assertion.detail.contains("MF-SQL-001"),
        "expected MF-SQL-001 in detail: {}",
        sql_assertion.detail
    );

    // 4. POST /api/actions/approve-pr with EMPTY repo -> defaults to project.name ("orders-core")
    // and surfaces in extended_snapshot().pr_approvals on both mf-ui and mf-control!
    let approve_body = serde_json::to_vec(&ApprovePrRequest {
        repo: String::new(),
        pr_number: 77,
        commit_sha: "deadbeef77".to_string(),
        actor: "principal-reviewer".to_string(),
        approved: true,
    })
    .unwrap();
    let approve_res = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("http://{ui_addr}/api/actions/approve-pr"))
                .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ORIGIN, format!("http://{ui_addr}"))
                .body(Full::new(Bytes::from(approve_body)))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(approve_res.status(), StatusCode::OK);
    let approve_json: Value =
        serde_json::from_slice(&approve_res.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(approve_json["recorded"], true);
    assert_eq!(approve_json["repo"], "orders-core");

    for server_addr in [ui_addr, cp_addr] {
        let ext_res = client
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!("http://{server_addr}/api/extended-snapshot"))
                    .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ext_res.status(), StatusCode::OK);
        let ext_snap: ConsoleExtendedSnapshot =
            serde_json::from_slice(&ext_res.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(ext_snap.pr_approvals.len(), 1);
        assert_eq!(ext_snap.pr_approvals[0].repo, "orders-core");
        assert_eq!(ext_snap.pr_approvals[0].pr_number, 77);
        assert_eq!(ext_snap.pr_approvals[0].commit_sha, "deadbeef77");
        assert_eq!(ext_snap.pr_approvals[0].actor_handle, "principal-reviewer");
        assert!(ext_snap.pr_approvals[0].approved);
    }

    cp_handle.shutdown().await;
    ui_srv.shutdown().await;
}

#[test]
fn profile_compare_separates_build_rss_from_service_rss_and_measures_artifacts() {
    let dir = tempfile::tempdir().unwrap();
    let base_bin = dir.path().join("app-v1.bin");
    let cand_bin = dir.path().join("app-v2.bin");
    std::fs::write(&base_bin, vec![0xAAu8; 4096]).unwrap();
    std::fs::write(&cand_bin, vec![0xBBu8; 3072]).unwrap();

    // 1. External build timing mode: build RSS must NOT inherit service runtime RSS,
    // artifact sizes must match disk metadata, and build_label must replace "(external)".
    let out1 = Command::new(bin_path())
        .args([
            "--root",
            dir.path().to_str().unwrap(),
            "--json",
            "profile",
            "compare",
            "--app",
            "orders-core",
            "--feature",
            "lean-binary",
            "--baseline-build-ms",
            "1850",
            "--candidate-build-ms",
            "1420",
            "--baseline-build-rss-mb",
            "640.5",
            "--candidate-build-rss-mb",
            "512.25",
            "--baseline-rss-mb",
            "96.0",
            "--candidate-rss-mb",
            "84.0",
            "--baseline-artifact",
            base_bin.to_str().unwrap(),
            "--candidate-artifact",
            cand_bin.to_str().unwrap(),
            "--build-label",
            "cargo build --release",
        ])
        .output()
        .expect("run profile compare with separated build rss");
    assert!(
        out1.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let prof1: FeatureComparisonProfile = serde_json::from_slice(&out1.stdout).unwrap();
    let b_build = prof1.baseline_build.expect("baseline_build present");
    let c_build = prof1.candidate_build.expect("candidate_build present");
    assert_eq!(b_build.command, "cargo build --release");
    assert_eq!(c_build.command, "cargo build --release");
    assert_eq!(b_build.duration_ms, 1850);
    assert_eq!(c_build.duration_ms, 1420);
    assert!((b_build.peak_rss_mb - 640.5).abs() < 1e-6);
    assert!((c_build.peak_rss_mb - 512.25).abs() < 1e-6);
    assert_eq!(b_build.artifact_size_bytes, Some(4096));
    assert_eq!(c_build.artifact_size_bytes, Some(3072));
    assert!((prof1.baseline_workload.peak_rss_mb - 96.0).abs() < 1e-6);
    assert!((prof1.candidate_workload.peak_rss_mb - 84.0).abs() < 1e-6);

    // 2. Default build label ("recorded build timing") when --build-label is omitted,
    // and build peak_rss_mb stays 0.0 even when service --baseline-rss-mb is 150 MB,
    // plus artifact size attached when --candidate-build-cmd produces an artifact!
    let built_cand = dir.path().join("built-cand.bin");
    let out2 = Command::new(bin_path())
        .args([
            "--root",
            dir.path().to_str().unwrap(),
            "--json",
            "profile",
            "compare",
            "--app",
            "orders-core",
            "--feature",
            "default-build-label",
            "--baseline-build-ms",
            "900",
            "--baseline-rss-mb",
            "150.0",
            "--candidate-build-cmd",
            &format!("printf '0123456789abcdef' > {}", built_cand.display()),
            "--candidate-artifact",
            built_cand.to_str().unwrap(),
        ])
        .output()
        .expect("run profile compare default build label");
    assert!(
        out2.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    let prof2: FeatureComparisonProfile = serde_json::from_slice(&out2.stdout).unwrap();
    let b_build2 = prof2.baseline_build.expect("baseline_build2 present");
    assert_eq!(b_build2.command, "recorded build timing");
    assert!((b_build2.peak_rss_mb - 0.0).abs() < 1e-6);
    assert!((prof2.baseline_workload.peak_rss_mb - 150.0).abs() < 1e-6);
    let c_build2 = prof2.candidate_build.expect("candidate_build2 present");
    assert_eq!(c_build2.artifact_size_bytes, Some(16));
}
