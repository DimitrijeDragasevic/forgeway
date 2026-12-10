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
    use std::collections::BTreeMap;
    use mf_cli::{persist_replay_corpus_in_state_dir, MakefastEngine};
    use mf_protocol::{
        ForkObjectKind, ForkSpec, HttpMessage, MakefastOperations, OutboundCall,
        RecordedExchange, ReplayCorpus, StorageBackendPreference,
    };
    use mf_ui::{start_interactive_ui_server_with_vapid, InteractiveConsoleHandler, VapidKeyPair};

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
    assert!(topo.nodes.iter().any(|n| n.kind == ForkObjectKind::SourceSnapshot));
    assert!(topo.nodes.iter().any(|n| n.kind == ForkObjectKind::CowVolume && n.name == "fork-pr-42"));
    assert!(topo.nodes.iter().any(|n| n.kind == ForkObjectKind::Service && n.name == "orders-api"));
    assert!(topo.nodes.iter().any(|n| n.kind == ForkObjectKind::Database && n.name == "orders-pg:15432"));
    assert!(topo.nodes.iter().any(|n| n.kind == ForkObjectKind::EgressSeal));
    assert!(topo.edges.len() >= 4);

    assert!(!ext.replay_sessions.is_empty());
    let sess = &ext.replay_sessions[0];
    assert_eq!(sess.source, "replay_corpus");
    assert!(sess.hops.iter().any(|h| h.protocol == "HTTP" && h.route == "/v1/orders"));
    assert!(sess.hops.iter().any(|h| h.protocol == "SQL" && h.sql_queries == 2));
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
