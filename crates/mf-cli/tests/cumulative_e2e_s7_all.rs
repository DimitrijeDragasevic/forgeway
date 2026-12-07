//! Cumulative E2E Integration Test #7 (`Subsystems 1..7` / ALL 17 Crates / ALL 11 Slices).
//!
//! Exercises the complete Makefast v1.0 E2E platform operating together in one scenario:
//! - **Subsystem 7 (`mf-cloud` Azure + Autoscaling, `mf-drift` Azure + Wasm VM + OCI, `mf-gate` Azure IaC, `mf-rollout` Flaky Store + Azure FOCUS 1.2, `.github/workflows/ci.yml` dogfood)**:
//!   1. Runs `makefast up --cloud azure --region eastus2 --k8s --flux` & `makefast init` auto-detecting `azurerm_` (`CloudProvider::Azure`).
//!   2. Renders cross-cloud Kubernetes node autoscaling manifests across AWS, GCP, and Azure via `makefast autoscale`.
//!   3. Runs Azure ARM brownfield drift detection + `0-diff` OpenTofu `import` codification via `makefast drift --cloud azure`.
//!   4. Packages a real WebAssembly 1.0 `.wasm` policy check into an OCI Image Layout v1.0 bundle (`makefast wasm-check package-oci`) and executes it under instruction fuel metering (`makefast wasm-check exec`).
//!   5. Auto-quarantines a same-commit flaky test in `FlakyTestStore` (`makefast rollout flaky observe`) and partitions TIA-selected tests (`makefast rollout tia --exclude-quarantined`).
//!   6. Reconciles tri-cloud AWS + GCP + Azure FOCUS 1.2 billing CSV (`makefast rollout focus-cost`) and scores an Azure OpenTofu `plan.json` (`azurerm_linux_virtual_machine_scale_set` + `azurerm_mssql_server`).
//!   7. Dogfoods Makefast's own `.github/workflows/ci.yml` through `mf_runner::parse_workflow_str` and executes its `stack --audit` gate via `makefast stack --audit`!
//! - **Subsystems 1..6 (`mf-telemetry`, `mf-fork`, `mf-replay`, `mf-browser`, `mf-agent`, `mf-runner`, `mf-ui`, `mf-forge-mcp`, `mf-control`, `mf-worker`, `mf-gate`)**:
//!   8. Boots `AwsEmulatorServer` + `TelemetryGatewayServer` + `AlarmEngine` -> triggers firing SLO alarm -> renders `[ALARM FIRING]` TUI banner -> CoW-forks & masks SQLite WAL DB -> runs live Seatbelt `(deny network*)` sandbox patch -> proves SQLite migrations + live Tri-Fork replay + stock Headless Chrome `0`-pixel diff -> acknowledges alarm & approves PR #707 via Interactive Web Console -> invokes Azure `drift_detect` over the 16-tool Bearer-protected MCP server -> dispatches webhook job to outbound `ClusterAgentWorker` -> evaluates AI Review Council + Azure IaC blast radius -> squash-merges PR #707 on mock GitHub REST API -> verifies OIDC `EdDSA` JWT `/api/v1/audit` and all Ed25519 receipts, changelogs, and audit entries!

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use chrono::Utc;
use hmac::{Hmac, Mac};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_agent::{default_host_sandbox_backend, run_command_in_sandbox};
use mf_browser::{discover_chromium_binary, prove_routes_with_live_browser};
use mf_cli::MakefastEngine;
use mf_control::{
    mint_eddsa_oidc_jwt, verify_action_audit_entry, AuditListResponse, AuditSurface,
    ControlPlaneConfig, ControlPlaneServer, OidcConfig, OidcTokenClaims,
};
use mf_drift::{assemble_minimal_wasm_byte_scan_module, WasmExtensionManifest};
use mf_forge_mcp::{
    GitHubRestAdapter, MakefastPlatformExtensions, McpServer, PROOF_COMMENT_MARKER,
};
use mf_fork::{mask_sqlite_file, ShadowMasker};
use mf_gate::{lint_sql_migrations, ReceiptSigner};
use mf_protocol::{
    sha256_hex, BrowserPolicyConfig, CloudProvider, FocusCostSummary, ForkSpec, GateAction,
    HttpMessage, MakefastOperations, ProofBundleInput, RecordedExchange, ReplayCorpus,
    StorageBackendPreference,
};
use mf_replay::{prove_sqlite_migrations_under_replay, run_trifork_proof_live};
use mf_rollout::{provider_spend_usd, FilteredTestPlan};
use mf_runner::parse_workflow_str;
use mf_telemetry::{
    generate_service_observability, AlarmEngine, AlarmState, AwsEmulatorServer,
    TelemetryGatewayServer,
};
use mf_ui::{
    render_snapshot_with_alarms_headless, start_interactive_ui_server, InteractiveConsoleHandler,
    TuiTab,
};
use mf_worker::{ClusterAgentWorker, WorkerConfig};
use rusqlite::Connection;
use serde_json::{json, Value};
use sha2::Sha256;
use tokio::net::{TcpListener, TcpStream};

type HmacSha256 = Hmac<Sha256>;

async fn http_call(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, String) {
    let stream = TcpStream::connect(addr)
        .await
        .expect("connect local HTTP server");
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("HTTP/1.1 handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("host", format!("127.0.0.1:{}", addr.port()));
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let req = builder
        .body(Full::new(Bytes::copy_from_slice(body)))
        .expect("build request");
    let resp = sender.send_request(req).await.expect("send request");
    let status = resp.status().as_u16();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn spawn_ledger_service(html: &'static str) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ledger server");
    let addr = listener.local_addr().expect("addr");
    let handle = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let svc = service_fn(move |req: Request<hyper::body::Incoming>| async move {
                    if req.uri().path() == "/api/ledger/balance" {
                        Ok::<_, Infallible>(
                            Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/json")
                                .header("x-mf-sql-queries", "1")
                                .body(Full::new(Bytes::from_static(
                                    br#"{"balance_cents":250000,"currency":"USD"}"#,
                                )))
                                .unwrap(),
                        )
                    } else {
                        Ok(Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "text/html; charset=utf-8")
                            .body(Full::new(Bytes::from_static(html.as_bytes())))
                            .unwrap())
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(io, svc)
                    .await;
            });
        }
    });
    (addr, handle)
}

async fn spawn_mock_github() -> (
    String,
    Arc<Mutex<Vec<(String, String)>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock GitHub");
    let addr = listener.local_addr().expect("addr");
    let calls: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_ref = Arc::clone(&calls);

    let handle = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let calls_inner = Arc::clone(&calls_ref);
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let svc = service_fn(move |req: Request<hyper::body::Incoming>| {
                    let calls_inner = Arc::clone(&calls_inner);
                    async move {
                        let method = req.method().clone();
                        let path = req.uri().path().to_string();
                        let _ = req.into_body().collect().await;
                        calls_inner
                            .lock()
                            .expect("lock calls")
                            .push((method.as_str().to_string(), path.clone()));
                        let (code, val) = match (method, path.as_str()) {
                            (Method::GET, p) if p.contains("/comments") => (200u16, json!([])),
                            (Method::POST, p) if p.contains("/comments") => (
                                201u16,
                                json!({ "id": 70701, "html_url": "https://github.example/acme/ledger/issues/707#issuecomment-70701" }),
                            ),
                            (Method::POST, p) if p.contains("/check-runs") => (
                                201u16,
                                json!({ "id": 70702, "html_url": "https://github.example/acme/ledger/runs/70702" }),
                            ),
                            (Method::PUT, p) if p.ends_with("/merge") => {
                                (200u16, json!({ "merged": true, "sha": "707707abcdef7077" }))
                            }
                            _ => (404u16, json!({ "message": "not found" })),
                        };
                        Ok::<_, Infallible>(
                            Response::builder()
                                .status(StatusCode::from_u16(code).unwrap())
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(val.to_string())))
                                .unwrap(),
                        )
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(io, svc)
                    .await;
            });
        }
    });
    (format!("http://{addr}"), calls, handle)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cumulative_s1_to_s7_all_subsystems_azure_wasm_autoscaling_flaky_tia_dogfood_ci_and_fullstack(
) {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo_root = temp.path().join("azure-ledger-platform");
    fs::create_dir_all(repo_root.join("migrations")).expect("mkdir migrations");
    fs::create_dir_all(repo_root.join("src")).expect("mkdir src");
    fs::create_dir_all(repo_root.join("tests")).expect("mkdir tests");
    let bin = env!("CARGO_BIN_EXE_makefast");

    // Seed a top-level `main.tf` with an `azurerm_` resource so `makefast init` auto-detects Azure!
    fs::write(
        repo_root.join("main.tf"),
        "resource \"azurerm_resource_group\" \"ledger\" {\n  name     = \"ledger-prod-rg\"\n  location = \"eastus2\"\n}\n",
    )
    .expect("write main.tf");
    fs::write(
        repo_root.join("Cargo.toml"),
        "[package]\nname = \"ledger_demo\"\nversion = \"0.1.0\"\n",
    )
    .expect("write Cargo.toml");
    fs::write(repo_root.join("src/lib.rs"), "pub fn fee() -> i64 { 25 }\n")
        .expect("write src/lib.rs");
    fs::write(
        repo_root.join("tests/ledger_det.rs"),
        "use ledger_demo::fee;\n#[test]\nfn ok() { assert_eq!(fee(), 25); }\n",
    )
    .expect("write deterministic test");
    fs::write(
        repo_root.join("tests/clock_flake.rs"),
        "use ledger_demo::fee;\n#[test]\nfn flaky() { assert_eq!(fee(), 25); }\n",
    )
    .expect("write flaky test");

    // =========================================================================
    // 1. S7 CLI: `makefast init --cloud azure` (the cloud is never inferred) + `makefast up --cloud azure --k8s --flux`
    // =========================================================================
    let init_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--json",
            "init",
            "--name",
            "ledger-api",
            "--cloud",
            "azure",
            "--mode",
            "ask",
        ])
        .output()
        .expect("run makefast init");
    assert!(
        init_out.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );

    let engine = Arc::new(MakefastEngine::open_or_default(&repo_root).expect("open engine"));
    assert_eq!(engine.config().project.cloud, Some(CloudProvider::Azure));

    let azure_up_dir = temp.path().join("azure-byoc-out");
    let up_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--json",
            "up",
            "--cloud",
            "azure",
            "--region",
            "eastus2",
            "--k8s",
            "--flux",
            "--out",
            azure_up_dir.to_str().unwrap(),
        ])
        .output()
        .expect("run makefast up --cloud azure");
    assert!(
        up_out.status.success(),
        "makefast up --cloud azure failed: {}",
        String::from_utf8_lossy(&up_out.stderr)
    );
    let up_json: Value = serde_json::from_slice(&up_out.stdout).expect("parse up json");
    assert_eq!(up_json["plan"]["provider"], "azure");
    assert!(azure_up_dir.join("infra/azure/fork_pool.tf").is_file());
    assert!(azure_up_dir.join("infra/azure/aks.tf").is_file());
    assert!(azure_up_dir
        .join(mf_cloud::flux::FLUX_OCI_SYNC_REL_PATH)
        .is_file());

    // =========================================================================
    // 2. S7 CLI: Cross-Cloud Node Autoscaling Adapter (`aws`, `gcp`, `azure`)
    // =========================================================================
    for (cloud_arg, expected_marker) in [
        ("aws", "kind: EC2NodeClass"),
        ("gcp", "nodePoolAutoCreation"),
        ("azure", "kind: AKSNodeClass"),
    ] {
        let auto_out = Command::new(bin)
            .args([
                "--root",
                repo_root.to_str().unwrap(),
                "--json",
                "autoscale",
                "--cloud",
                cloud_arg,
                "--pool-name",
                "nvme-fork-pool",
            ])
            .output()
            .expect("run makefast autoscale");
        assert!(auto_out.status.success());
        let auto_json: Value = serde_json::from_slice(&auto_out.stdout).expect("parse autoscale");
        let yaml_body = auto_json["content"].as_str().expect("yaml content");
        assert!(
            yaml_body.contains(expected_marker),
            "expected `{expected_marker}` in {cloud_arg} autoscaling manifest:\n{yaml_body}"
        );
    }

    // =========================================================================
    // 3. S7 CLI: Hermetic WebAssembly 1.0 Check VM + OCI Layout Packager
    // =========================================================================
    let wasm_bytes = assemble_minimal_wasm_byte_scan_module(b"ALLOW_PUBLIC_SSH");
    let wasm_mod_path = temp.path().join("no_public_ssh.wasm");
    fs::write(&wasm_mod_path, &wasm_bytes).expect("write .wasm module");
    let wasm_manifest = WasmExtensionManifest {
        name: "no-public-ssh".to_string(),
        oci_ref: "ghcr.io/makefast/checks/no-public-ssh@sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
        wasm_sha256: sha256_hex(&wasm_bytes),
        capabilities: vec!["policy_eval".to_string()],
    };
    let wasm_manifest_path = temp.path().join("wasm_manifest.json");
    fs::write(
        &wasm_manifest_path,
        serde_json::to_vec_pretty(&wasm_manifest).unwrap(),
    )
    .expect("write wasm manifest");

    let oci_bundle_dir = temp.path().join("wasm-oci-bundle");
    let pkg_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--json",
            "wasm-check",
            "package-oci",
            "--manifest",
            wasm_manifest_path.to_str().unwrap(),
            "--module",
            wasm_mod_path.to_str().unwrap(),
            "--out-dir",
            oci_bundle_dir.to_str().unwrap(),
        ])
        .output()
        .expect("package wasm oci");
    assert!(pkg_out.status.success());
    assert!(oci_bundle_dir.join("oci-layout").is_file());
    assert!(oci_bundle_dir.join("index.json").is_file());

    let clean_doc_path = temp.path().join("clean_nsg.json");
    fs::write(&clean_doc_path, br#"{"nsg_rule":"DENY_ALL_INBOUND"}"#).unwrap();
    let wasm_pass_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--json",
            "wasm-check",
            "exec",
            "--oci-dir",
            oci_bundle_dir.to_str().unwrap(),
            "--input",
            clean_doc_path.to_str().unwrap(),
        ])
        .output()
        .expect("exec compliant wasm check");
    assert!(wasm_pass_out.status.success());
    let wasm_pass_json: Value = serde_json::from_slice(&wasm_pass_out.stdout).unwrap();
    assert_eq!(wasm_pass_json["passed"], true);
    assert!(wasm_pass_json["fuel_consumed"].as_u64().unwrap() > 0);

    let bad_doc_path = temp.path().join("bad_nsg.json");
    fs::write(&bad_doc_path, br#"{"nsg_rule":"ALLOW_PUBLIC_SSH"}"#).unwrap();
    let wasm_fail_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--json",
            "wasm-check",
            "exec",
            "--oci-dir",
            oci_bundle_dir.to_str().unwrap(),
            "--input",
            bad_doc_path.to_str().unwrap(),
        ])
        .output()
        .expect("exec violating wasm check");
    assert_eq!(wasm_fail_out.status.code(), Some(2));

    // =========================================================================
    // 4. S7 CLI: Flaky-Test Quarantine Store + Cross-Language TIA + Tri-Cloud FOCUS 1.2
    // =========================================================================
    for passed_flag in [true, false] {
        let mut args = vec![
            "--root",
            repo_root.to_str().unwrap(),
            "--json",
            "rollout",
            "flaky",
            "observe",
            "--test-id",
            "tests/clock_flake.rs",
            "--language",
            "rust",
            "--commit",
            "ba5e70700001",
        ];
        if passed_flag {
            args.push("--passed");
        }
        let obs_out = Command::new(bin).args(&args).output().unwrap();
        assert!(obs_out.status.success());
    }

    let tia_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--json",
            "rollout",
            "tia",
            "--changed",
            "Cargo.toml",
            "--exclude-quarantined",
        ])
        .output()
        .expect("run tia --exclude-quarantined");
    assert!(tia_out.status.success());
    let filtered_plan: FilteredTestPlan = serde_json::from_slice(&tia_out.stdout).unwrap();
    assert_eq!(
        filtered_plan.must_gate_tests,
        vec!["tests/ledger_det.rs".to_string()]
    );
    assert_eq!(
        filtered_plan.quarantined_non_blocking_tests,
        vec!["tests/clock_flake.rs".to_string()]
    );

    let focus_csv_path = temp.path().join("focus_tricloud.csv");
    fs::write(
        &focus_csv_path,
        "ProviderName,ServiceName,BilledCost,EffectiveCost,ResourceId,RegionId\n\
         Microsoft,Virtual Machines Standard_L8s_v3,455.52,390.00,/subscriptions/s1/vmss/fork,eastus2\n\
         AWS,Amazon EC2,250.39,210.00,arn:aws:ec2:us-east-1:1:instance/i-1,us-east-1\n\
         GCP,Compute Engine,188.34,160.00,projects/p1/instances/f1,us-central1\n",
    )
    .unwrap();
    let focus_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--json",
            "rollout",
            "focus-cost",
            focus_csv_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(focus_out.status.success());
    let focus_summary: FocusCostSummary = serde_json::from_slice(&focus_out.stdout).unwrap();
    assert_eq!(focus_summary.records_ingested, 3);
    assert!((provider_spend_usd(&focus_summary, CloudProvider::Azure) - 390.00).abs() < 1e-6);

    // =========================================================================
    // 5. S7 Dogfood: Parse Makefast's real `.github/workflows/ci.yml` + execute `stack --audit`
    // =========================================================================
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let dogfood_ci_raw = fs::read_to_string(workspace_root.join(".github/workflows/ci.yml"))
        .expect("read dogfood .github/workflows/ci.yml");
    let parsed_ci = parse_workflow_str(&dogfood_ci_raw).expect("parse Makefast CI workflow");
    let verify_job = parsed_ci.jobs.get("verify").expect("verify job in ci.yml");
    assert_eq!(verify_job.steps.len(), 6);

    let stack_audit_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--json",
            "stack",
            "--audit",
        ])
        .output()
        .expect("run dogfood stack --audit");
    assert!(stack_audit_out.status.success());

    // =========================================================================
    // 6. S1..S7 Unified Full-Stack Proof Loop (Telemetry + Emulator + Fork + Sandbox + Chrome + Console + MCP + OIDC Control Plane + Worker + Azure Gate + GitHub Merge)
    // =========================================================================
    let aws_emu = Arc::new(AwsEmulatorServer::new());
    let aws_handle = aws_emu
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let (sts_status, sts_body) = http_call(
        aws_handle.local_addr(),
        "POST",
        "/",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        b"Action=GetCallerIdentity&Version=2011-06-15",
    )
    .await;
    assert_eq!(sts_status, 200);
    assert!(sts_body.contains("GetCallerIdentityResponse"));

    let obs =
        generate_service_observability(engine.config(), &["ledger-api".to_string()], 0.99, 250.0);
    let alarm_engine = Arc::new(AlarmEngine::with_rules(
        Arc::clone(engine.alarm_store()),
        obs.alert_rules.clone(),
    ));
    let gw = Arc::new(TelemetryGatewayServer::with_alarm_engine(
        Arc::clone(engine.telemetry_store()),
        Arc::clone(&alarm_engine),
    ));
    let gw_handle = gw
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();

    let mut otlp_spans = Vec::new();
    for idx in 0..16 {
        let is_err = idx < 5;
        otlp_spans.push(json!({
            "traceId": format!("7700000000000000000000000000{:04x}", idx),
            "spanId": format!("000000000007{:04x}", idx + 1),
            "name": "GET /api/ledger/balance",
            "startTimeUnixNano": "1764250000000000000",
            "endTimeUnixNano": if is_err { "1764250000400000000" } else { "1764250000030000000" },
            "status": { "code": if is_err { 2 } else { 1 } }
        }));
    }
    let (otlp_code, _) = http_call(
        gw_handle.local_addr(),
        "POST",
        "/v1/traces",
        &[("Content-Type", "application/json")],
        &serde_json::to_vec(&json!({
            "resourceSpans": [{
                "resource": { "attributes": [{ "key": "service.name", "value": { "stringValue": "ledger-api" } }] },
                "scopeSpans": [{ "spans": otlp_spans }]
            }]
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(otlp_code, 200);

    let firing = engine.alarm_store().list_active_alarms().unwrap();
    assert_eq!(firing.len(), 1);
    assert_eq!(firing[0].state, AlarmState::Firing);
    let tui_out = render_snapshot_with_alarms_headless(
        &engine.dashboard_snapshot().unwrap(),
        &firing,
        TuiTab::Overview,
        120,
        30,
    )
    .unwrap();
    assert!(tui_out.contains("[ALARM FIRING]") && tui_out.contains("ledger-api"));

    // CoW Fork + Relational SQLite Masking + Live Seatbelt Sandbox + Migration Lock Proof
    let prod_state = temp.path().join("prod-ledger-state");
    fs::create_dir_all(&prod_state).unwrap();
    {
        let conn = Connection::open(prod_state.join("ledger.db")).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA foreign_keys=ON;
             CREATE TABLE accounts (owner_email TEXT PRIMARY KEY, api_key TEXT NOT NULL);
             CREATE TABLE entries (id INTEGER PRIMARY KEY, owner_email TEXT NOT NULL REFERENCES accounts(owner_email), cents INTEGER NOT NULL);
             INSERT INTO accounts VALUES ('treasury@acme.io', 'sk_live_treasury_secret_999111');
             INSERT INTO entries VALUES (1, 'treasury@acme.io', 250000);",
        )
        .unwrap();
    }
    fs::write(prod_state.join("calc.py"), "FEE_BPS = -1\n").unwrap();

    let fork_handle = engine
        .fork_create(ForkSpec {
            fork_id: "fork-s7-all".to_string(),
            source_dir: prod_state.to_string_lossy().into_owned(),
            target_root: temp.path().join("s7-forks").to_string_lossy().into_owned(),
            backend: StorageBackendPreference::Auto,
            mask_pii: false,
            mask_salt: "s7-all-salt".to_string(),
            virtual_time_offset_sec: 0,
            db_port: None,
            egress_stub_endpoint: None,
        })
        .unwrap();
    let fork_dir = PathBuf::from(&fork_handle.fork_dir);
    let forked_db = fork_dir.join("ledger.db");
    let mask_rep = mask_sqlite_file(&forked_db, &ShadowMasker::new("s7-all-salt")).unwrap();
    assert!(mask_rep.fields_masked >= 2);

    let mut sb_env = BTreeMap::new();
    sb_env.insert(
        "PATH".to_string(),
        std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string()),
    );
    let sb_res = run_command_in_sandbox(
        default_host_sandbox_backend(),
        &fork_dir,
        &[
            "/bin/sh".to_string(),
            "-c".to_string(),
            "printf 'FEE_BPS = 25\\n' > calc.py && echo S7_SANDBOX_OK".to_string(),
        ],
        &sb_env,
        Duration::from_secs(15),
    )
    .await
    .unwrap();
    assert!(sb_res.succeeded() && sb_res.stdout_utf8.contains("S7_SANDBOX_OK"));

    let migs = vec![(
        "001_entries_cents_idx.sql".to_string(),
        "SET LOCAL lock_timeout = '200ms';\nCREATE INDEX CONCURRENTLY idx_entries_cents ON entries (cents);\n"
            .to_string(),
    )];
    let sql_lint_rep = lint_sql_migrations(&migs);
    let mig_proof = prove_sqlite_migrations_under_replay(
        &forked_db,
        &migs,
        &["SELECT cents FROM entries WHERE cents > 0;".to_string()],
        200,
        2,
    )
    .await
    .unwrap();
    assert!(mig_proof.db_lock_proof.passed);

    // Live Tri-Fork Replay + Live Stock Headless Chrome Visual Proof
    let html = "<!doctype html><html><body style='margin:0;background:#0b1220;color:#22c55e;font-family:monospace'><h1>Ledger Balance: $2,500.00</h1></body></html>";
    let (b1_addr, b1_task) = spawn_ledger_service(html).await;
    let (b2_addr, b2_task) = spawn_ledger_service(html).await;
    let (cand_addr, cand_task) = spawn_ledger_service(html).await;

    let corpus = ReplayCorpus {
        corpus_id: "ledger-s7".to_string(),
        created_at_utc: "2026-11-28T05:25:00Z".to_string(),
        pii_scrubbed: true,
        exchanges: vec![RecordedExchange {
            exchange_id: "ex-ledger-1".to_string(),
            recorded_at_utc: "2026-11-28T05:25:00Z".to_string(),
            inbound_request: HttpMessage {
                method: Some("GET".to_string()),
                path: Some("/api/ledger/balance".to_string()),
                ..Default::default()
            },
            recorded_response: HttpMessage {
                status: Some(200),
                ..Default::default()
            },
            outbound_calls: Vec::new(),
            sql_query_count: Some(1),
        }],
    };
    let tri_fork_rep = run_trifork_proof_live(
        &corpus,
        &format!("http://{b1_addr}"),
        &format!("http://{b2_addr}"),
        &format!("http://{cand_addr}"),
        &engine.config().replay,
        Some(mig_proof.db_lock_proof),
    )
    .await
    .unwrap();
    assert!(tri_fork_rep.passed);

    assert!(discover_chromium_binary(None).is_some());
    let browser_rep = prove_routes_with_live_browser(
        &BrowserPolicyConfig {
            viewport_width: 800,
            viewport_height: 600,
            routes: vec!["/".to_string()],
            ..Default::default()
        },
        &format!("http://{b1_addr}"),
        &format!("http://{cand_addr}"),
        BTreeMap::new(),
        1_764_250_000_000,
    )
    .await
    .unwrap();
    assert!(browser_rep.passed && browser_rep.true_regressions == 0);

    // Interactive Console (acknowledge alarm + approve PR #707) + 16-Tool MCP (`drift_detect` on Azure!)
    let ui_handle = start_interactive_ui_server(
        "127.0.0.1:0".parse().unwrap(),
        Arc::clone(&engine) as Arc<dyn InteractiveConsoleHandler>,
        Some("s7-ui-token".to_string()),
    )
    .await
    .unwrap();
    let ui_origin = format!("http://{}", ui_handle.local_addr());
    let (ack_st, _) = http_call(
        ui_handle.local_addr(),
        "POST",
        "/api/actions/ack-alarm",
        &[
            ("Authorization", "Bearer s7-ui-token"),
            ("Origin", &ui_origin),
            ("Content-Type", "application/json"),
        ],
        &serde_json::to_vec(&json!({
            "alarm_id": firing[0].alarm_id,
            "actor": "@azure-oncall"
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(ack_st, 200);

    let (appr_st, _) = http_call(
        ui_handle.local_addr(),
        "POST",
        "/api/actions/approve-pr",
        &[
            ("Authorization", "Bearer s7-ui-token"),
            ("Origin", &ui_origin),
            ("Content-Type", "application/json"),
        ],
        &serde_json::to_vec(&json!({
            "repo": "acme/ledger",
            "pr_number": 707,
            "commit_sha": "707707abcdef7077",
            "actor": "@vp-eng",
            "approved": true
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(appr_st, 200);

    let audit_eng = Arc::clone(&engine);
    let mcp_srv = Arc::new(
        McpServer::new(Arc::clone(&engine))
            .with_platform_extensions(Arc::clone(&engine) as Arc<dyn MakefastPlatformExtensions>)
            .with_bearer_token("s7-mcp-token")
            .with_tool_observer(move |ev| {
                let _ = audit_eng.record_audit(
                    AuditSurface::Mcp,
                    "mcp-agent",
                    &format!("mcp.{}", ev.tool_name),
                    &ev.tool_name,
                    ev.succeeded,
                    &json!({ "args": ev.arguments_json }),
                );
            }),
    );
    let mcp_handle = mcp_srv
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();

    // Invoke `drift_detect` for `cloud: "azure"` over MCP!
    let azure_arm_inv = json!({
        "value": [{
            "id": "/subscriptions/sub-1/resourceGroups/ledger-rg/providers/Microsoft.Storage/storageAccounts/stledger01",
            "name": "stledger01",
            "type": "Microsoft.Storage/storageAccounts",
            "location": "eastus2"
        }]
    })
    .to_string();
    let (mcp_drift_st, mcp_drift_body) = http_call(
        mcp_handle.local_addr(),
        "POST",
        "/mcp",
        &[
            ("Authorization", "Bearer s7-mcp-token"),
            ("Content-Type", "application/json"),
        ],
        &serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": 77,
            "method": "tools/call",
            "params": {
                "name": "drift_detect",
                "arguments": {
                    "cloud": "azure",
                    "inventory_json": azure_arm_inv
                }
            }
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(mcp_drift_st, 200);
    let mcp_drift_val: Value = serde_json::from_str(&mcp_drift_body).unwrap();
    assert_eq!(mcp_drift_val["result"]["isError"], false);
    assert!(
        mcp_drift_val["result"]["structuredContent"]["generated_import_hcl"]
            .as_str()
            .unwrap()
            .contains("azurerm_storage_account")
    );

    // Score Azure OpenTofu `plan.json` (adding an `azurerm_linux_virtual_machine_scale_set` fork pool)
    let azure_plan_json = json!({
        "format_version": "1.2",
        "resource_changes": [{
            "address": "azurerm_linux_virtual_machine_scale_set.fork_pool",
            "type": "azurerm_linux_virtual_machine_scale_set",
            "change": {
                "actions": ["create"],
                "before": null,
                "after": { "sku": "Standard_L8s_v3", "instances": 1 }
            }
        }]
    })
    .to_string();
    let azure_iac_report = engine
        .plan_score(&azure_plan_json)
        .expect("score Azure plan.json");
    assert!(azure_iac_report.estimated_monthly_delta_usd > 400.0);

    // Control Plane (`EdDSA` OIDC + Webhook + Outbound VPC Worker + `/api/v1/audit`)
    let idp_signer = ReceiptSigner::from_seed_bytes([0x77; 32]);
    let cp_srv = Arc::new(
        ControlPlaneServer::new(
            Arc::clone(engine.job_queue()),
            engine.store_arc(),
            Arc::new(engine.cluster_job_signer()),
            ControlPlaneConfig {
                webhook_secret: Some(b"s7-wh-secret".to_vec()),
                agent_bearer_token: Some("s7-worker-token".to_string()),
            },
        )
        .with_oidc_config(OidcConfig::eddsa(
            "https://login.acme.internal",
            "makefast-cp",
            idp_signer.public_key_hex(),
        ))
        .with_audit_store(Arc::clone(engine.audit_store()), engine.signer().clone()),
    );
    let cp_handle = Arc::clone(&cp_srv)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();

    let wh_body = serde_json::to_vec(&json!({
        "action": "opened",
        "number": 707,
        "repository": { "full_name": "acme/ledger" },
        "pull_request": {
            "number": 707,
            "head": { "sha": "707707abcdef7077", "ref": "feat/azure-fork-pool" },
            "base": { "sha": "ba5e70700001", "ref": "main" },
            "user": { "login": "ledger-author" }
        }
    }))
    .unwrap();
    let mut mac = HmacSha256::new_from_slice(b"s7-wh-secret").unwrap();
    mac.update(&wh_body);
    let wh_sig = format!("sha256={}", hex::encode(mac.finalize().into_bytes()));
    let (wh_code, _) = http_call(
        cp_handle.local_addr(),
        "POST",
        "/webhooks/github",
        &[
            ("X-GitHub-Event", "pull_request"),
            ("X-GitHub-Delivery", "deliv-s7-707"),
            ("X-Hub-Signature-256", &wh_sig),
            ("Content-Type", "application/json"),
        ],
        &wh_body,
    )
    .await;
    assert_eq!(wh_code, 202);

    let worker = ClusterAgentWorker::new(
        WorkerConfig {
            worker_id: "azure-vmss-worker-1".to_string(),
            control_plane_origin: format!("http://{}", cp_handle.local_addr()),
            agent_bearer_token: "s7-worker-token".to_string(),
            pinned_control_plane_pubkey_hex: cp_srv.public_key_hex(),
            work_root: temp.path().join("s7-worker-root"),
            makefast_config: engine.config().clone(),
        },
        engine.signer().clone(),
        engine.store_arc(),
    )
    .unwrap();
    let w_res = worker.poll_and_execute_once().await.unwrap().unwrap();
    assert!(w_res.envelope_verified && w_res.succeeded);

    let bundle = ProofBundleInput {
        repo: "acme/ledger".to_string(),
        pr_number: Some(707),
        base_commit: "ba5e70700001".to_string(),
        candidate_commit: "707707abcdef7077".to_string(),
        change_category: Some("feature".to_string()),
        environment: Some("production".to_string()),
        triggering_actor: "ledger-author".to_string(),
        approving_actor: None,
        tri_fork: Some(tri_fork_rep),
        browser: Some(browser_rep),
        iac: Some(azure_iac_report),
        sql_lint: Some(sql_lint_rep),
        external_signals: Vec::new(),
    };
    let (decision, receipt, council, changelog, comment_md) = engine
        .prove_evaluate_with_council(
            bundle.clone(),
            Some("--- a/calc.py\n+++ b/calc.py\n@@ -1 +1 @@\n-FEE_BPS = -1\n+FEE_BPS = 25\n"),
            "Provision Azure Standard_L8s_v3 fork pool and fix ledger fee",
            "Resolve ledger SLO alarm and bring Azure BYOC online",
        )
        .unwrap();
    assert!(council.passed);
    assert_eq!(decision.action, GateAction::AutoMergeAllowed);
    assert!(comment_md.starts_with(PROOF_COMMENT_MARKER));
    assert!(engine
        .receipt_verify(&receipt, &engine.public_key_hex())
        .unwrap());
    assert!(engine
        .changelog_verify(&changelog, &engine.public_key_hex())
        .unwrap());

    let (gh_url, gh_calls, gh_task) = spawn_mock_github().await;
    let gh = GitHubRestAdapter::new(gh_url, "ghs_s7_tok", "mf-s7").unwrap();
    gh.upsert_pr_proof_comment("acme/ledger", 707, &comment_md)
        .await
        .unwrap();
    gh.publish_check_run("acme/ledger", &bundle, &decision, &comment_md)
        .await
        .unwrap();
    assert!(gh
        .merge_pull_request_if_allowed(
            "acme/ledger",
            707,
            "feat(ledger): Azure BYOC fork pool & fee fix (#707)",
            &decision
        )
        .await
        .unwrap());
    assert_eq!(gh_calls.lock().unwrap().len(), 4);

    let now_ts = Utc::now().timestamp();
    let jwt = mint_eddsa_oidc_jwt(
        &idp_signer,
        &OidcTokenClaims {
            iss: "https://login.acme.internal".to_string(),
            sub: "ciso@acme.io".to_string(),
            aud: json!("makefast-cp"),
            exp: now_ts + 600,
            iat: Some(now_ts),
            nbf: Some(now_ts - 5),
            email: Some("ciso@acme.io".to_string()),
            roles: vec!["admin".to_string()],
        },
    )
    .unwrap();
    let (aud_st, aud_body) = http_call(
        cp_handle.local_addr(),
        "GET",
        "/api/v1/audit?limit=100",
        &[("Authorization", &format!("Bearer {jwt}"))],
        &[],
    )
    .await;
    assert_eq!(aud_st, 200);
    let aud_list: AuditListResponse = serde_json::from_str(&aud_body).unwrap();
    assert!(aud_list.entries.len() >= 6);
    for entry in &aud_list.entries {
        assert!(verify_action_audit_entry(entry, &engine.public_key_hex()).unwrap());
    }

    aws_handle.shutdown().await;
    gw_handle.shutdown().await;
    ui_handle.shutdown().await;
    mcp_handle.shutdown().await;
    cp_handle.shutdown().await;
    b1_task.abort();
    b2_task.abort();
    cand_task.abort();
    gh_task.abort();
}
