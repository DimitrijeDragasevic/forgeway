//! Full-system end-to-end integration test exercising all 6 workspace crates
//! (`mf-protocol`, `mf-fork`, `mf-replay`, `mf-browser`, `mf-gate`, `mf-forge-mcp`)
//! merged through `mf-cli` (`MakefastEngine` + `makefast` binary).

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fs;
use std::net::SocketAddr;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_browser::prove_routes_over_ws;
use mf_cli::MakefastEngine;
use mf_forge_mcp::{
    build_check_run_payload, plan_pr_comment_upsert, CommentUpsertPlan, McpServer,
    PROOF_COMMENT_MARKER,
};
use mf_gate::lint_migrations_dir;
use mf_protocol::{
    ApprovalMode, BrowserPolicyConfig, DbLockProof, FlakeVerdict, ForkSpec, GateAction,
    MakefastOperations, OutboundCall, ProofBundleInput, RiskLevel, StorageBackendPreference,
};
use mf_replay::{run_trifork_proof_live, start_egress_stub_server, start_recording_proxy};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

async fn spawn_mock_app_server(
    variant: &'static str,
    egress_origin: String,
    sql_queries: u64,
) -> (SocketAddr, tokio::sync::oneshot::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind app");
    let addr = listener.local_addr().expect("addr");
    let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();
    let nonce_counter = Arc::new(AtomicU64::new(1));

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut rx => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { break };
                    let egress = egress_origin.clone();
                    let counter = Arc::clone(&nonce_counter);
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req: Request<hyper::body::Incoming>| {
                            let egress = egress.clone();
                            let counter = Arc::clone(&counter);
                            async move {
                                let path = req.uri().path().to_string();
                                let seq = counter.fetch_add(1, Ordering::SeqCst);

                                // Call sealed outbound stub (e.g. Stripe tax service)
                                let tax_rate = fetch_stub_tax_rate(&egress).await;

                                let (status, body_json) = match (variant, path.as_str()) {
                                    ("base_a", "/api/checkout") => (
                                        200u16,
                                        serde_json::json!({
                                            "request_id": format!("req-a-{seq}"),
                                            "generated_at": "2026-11-27T15:00:01Z",
                                            "subtotal_cents": 1000,
                                            "tax_cents": tax_rate,
                                            "total_cents": 1000 + tax_rate
                                        }),
                                    ),
                                    ("base_b", "/api/checkout") => (
                                        200u16,
                                        serde_json::json!({
                                            "request_id": format!("req-b-{seq}-different"),
                                            "generated_at": "2026-11-27T15:00:09Z",
                                            "subtotal_cents": 1000,
                                            "tax_cents": tax_rate,
                                            "total_cents": 1000 + tax_rate
                                        }),
                                    ),
                                    ("candidate_safe", "/api/checkout") => (
                                        200u16,
                                        serde_json::json!({
                                            "request_id": format!("req-cand-{seq}"),
                                            "generated_at": "2026-11-27T15:00:42Z",
                                            "subtotal_cents": 1000,
                                            "tax_cents": tax_rate,
                                            "total_cents": 1000 + tax_rate,
                                            "tax_jurisdiction": "EU-VAT"
                                        }),
                                    ),
                                    ("candidate_broken", "/api/checkout") => (
                                        200u16,
                                        serde_json::json!({
                                            "request_id": format!("req-bad-{seq}"),
                                            "generated_at": "2026-11-27T15:00:55Z",
                                            "subtotal_cents": 1000,
                                            "total_cents": 9999
                                        }),
                                    ),
                                    _ => (404u16, serde_json::json!({ "error": "not_found" })),
                                };

                                let payload = serde_json::to_string(&body_json).unwrap();
                                let resp = Response::builder()
                                    .status(StatusCode::from_u16(status).unwrap())
                                    .header("content-type", "application/json")
                                    .header("x-mf-sql-queries", sql_queries.to_string())
                                    .body(Full::new(Bytes::from(payload)))
                                    .unwrap();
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

    (addr, tx)
}

async fn fetch_stub_tax_rate(egress_origin: &str) -> i64 {
    let addr_str = egress_origin.trim_start_matches("http://");
    let Ok(stream) = tokio::net::TcpStream::connect(addr_str).await else {
        return -1;
    };
    let io = TokioIo::new(stream);
    let Ok((mut sender, conn)) = hyper::client::conn::http1::handshake(io).await else {
        return -1;
    };
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let req = Request::builder()
        .method("POST")
        .uri("/v1/tax/quote")
        .header("host", addr_str)
        .header("x-makefast-target-origin", "https://api.stripe.com")
        .body(Full::new(Bytes::from_static(br#"{"amount":1000}"#)))
        .unwrap();
    let Ok(resp) = sender.send_request(req).await else {
        return -1;
    };
    let Ok(collected) = resp.into_body().collect().await else {
        return -1;
    };
    let v: serde_json::Value = serde_json::from_slice(&collected.to_bytes()).unwrap_or_default();
    v.get("tax_cents").and_then(|n| n.as_i64()).unwrap_or(-1)
}

async fn spawn_mock_cdp_browser(dom_label: &'static str, pixel_byte: u8) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind cdp");
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let Ok(ws) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                let (mut sink, mut source) = ws.split();
                while let Some(Ok(Message::Text(txt))) = source.next().await {
                    let Ok(cmd) = serde_json::from_str::<serde_json::Value>(&txt) else {
                        continue;
                    };
                    let Some(id) = cmd.get("id").and_then(|v| v.as_u64()) else {
                        continue;
                    };
                    let method = cmd.get("method").and_then(|v| v.as_str()).unwrap_or("");

                    if method == "Page.navigate" {
                        // Emit Fetch.requestPaused for /favicon.ico mid-navigation to test non-deadlocking fulfillment.
                        let pause = serde_json::json!({
                            "method": "Fetch.requestPaused",
                            "params": {
                                "requestId": "req-fav-1",
                                "request": { "url": "http://127.0.0.1:3000/favicon.ico", "method": "GET" }
                            }
                        });
                        let _ = sink.send(Message::Text(pause.to_string().into())).await;
                    }

                    let result = match method {
                        "Runtime.evaluate" => serde_json::json!({
                            "result": { "type": "string", "value": format!("<html><body>{dom_label}</body></html>") }
                        }),
                        "Page.captureScreenshot" => {
                            use mf_protocol::sha256_hex;
                            let _ = sha256_hex(&[pixel_byte]);
                            // 4 pixels RGBA (16 bytes) encoded as base64
                            let raw = vec![pixel_byte; 16];
                            let b64 = {
                                // manual standard base64 for 16 identical bytes or serde_json
                                encode_base64_16(&raw)
                            };
                            serde_json::json!({ "data": b64 })
                        }
                        "Page.addScriptToEvaluateOnNewDocument" => {
                            serde_json::json!({ "identifier": "1" })
                        }
                        "Page.navigate" => serde_json::json!({ "frameId": "main" }),
                        _ => serde_json::json!({}),
                    };

                    let reply = serde_json::json!({ "id": id, "result": result });
                    if sink
                        .send(Message::Text(reply.to_string().into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });
        }
    });

    format!("ws://{addr}/devtools/page/mock")
}

fn encode_base64_16(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[tokio::test]
async fn full_end_to_end_system_merge_flow_passes_and_catches_regressions() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let repo_root = workspace.path().join("acme-checkout");
    fs::create_dir_all(repo_root.join("migrations")).unwrap();

    // 1. Seed a Golden Parent directory with Postgres config, raw PII, and live Stripe secret
    let golden_parent = workspace.path().join("golden-parent");
    fs::create_dir_all(&golden_parent).unwrap();
    fs::write(golden_parent.join("PG_VERSION"), "18\n").unwrap();
    fs::write(
        golden_parent.join("postgresql.conf"),
        "max_connections = 100\n",
    )
    .unwrap();
    fs::write(golden_parent.join("postmaster.pid"), "99999\n").unwrap();
    fs::write(
        golden_parent.join("seed.sql"),
        "INSERT INTO customers (email, api_token) VALUES ('ceo@acme.io', 'sk_live_9876543210abcdef');\n",
    )
    .unwrap();
    fs::write(
        golden_parent.join("orders.json"),
        r#"{"customer_email":"ceo@acme.io","amount":1000}"#,
    )
    .unwrap();

    // 2. Write a clean zero-downtime SQL migration + makefast.toml in `ask` mode
    fs::write(
        repo_root.join("migrations/001_add_tax_idx.sql"),
        "SET LOCAL lock_timeout = '200ms';\nCREATE INDEX CONCURRENTLY idx_orders_tax ON orders (tax_cents);\n",
    )
    .unwrap();
    fs::write(
        repo_root.join("makefast.toml"),
        r#"
[project]
name = "acme-checkout"
cloud = "aws"

[approval]
mode = "ask"
require_distinct_approver = true

[approval.overrides]
dependencies = "auto"
"#,
    )
    .unwrap();

    // 3. Open unified MakefastEngine and drive CoW Fork creation through MCP JSON-RPC `2026-07-28`!
    let engine = Arc::new(MakefastEngine::open_or_default(&repo_root).unwrap());
    assert_eq!(engine.config().approval.mode, ApprovalMode::Ask);
    let mcp = Arc::new(McpServer::new(Arc::clone(&engine)));

    let init_resp = mcp
        .handle_jsonrpc_str(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
        .expect("initialize reply");
    assert!(init_resp.contains("2026-07-28"));

    let fork_spec = ForkSpec {
        fork_id: "pr-42-cand".to_string(),
        source_dir: golden_parent.to_string_lossy().into_owned(),
        target_root: repo_root
            .join(".makefast/forks")
            .to_string_lossy()
            .into_owned(),
        backend: StorageBackendPreference::Auto,
        mask_pii: true,
        mask_salt: "e2e-salt".to_string(),
        virtual_time_offset_sec: -3600,
        db_port: Some(15432),
        egress_stub_endpoint: Some("http://127.0.0.1:19000".to_string()),
    };
    let call_fork = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "fork_create",
            "arguments": fork_spec
        }
    });
    let fork_resp_raw = mcp
        .handle_jsonrpc_str(&call_fork.to_string())
        .expect("fork_create reply");
    let fork_resp: serde_json::Value = serde_json::from_str(&fork_resp_raw).unwrap();
    assert_eq!(fork_resp["result"]["isError"], false);

    // Verify CoW fork masked PII & secrets deterministically while leaving Golden Parent untouched!
    let fork_dir = repo_root.join(".makefast/forks/pr-42-cand");
    assert!(!fork_dir.join("postmaster.pid").exists());
    let masked_sql = fs::read_to_string(fork_dir.join("seed.sql")).unwrap();
    let masked_json = fs::read_to_string(fork_dir.join("orders.json")).unwrap();
    assert!(!masked_sql.contains("ceo@acme.io"));
    assert!(!masked_sql.contains("sk_live_9876543210abcdef"));
    assert!(masked_sql.contains("@masked.invalid"));
    assert!(masked_json.contains("@masked.invalid"));
    let parent_sql = fs::read_to_string(golden_parent.join("seed.sql")).unwrap();
    assert!(parent_sql.contains("ceo@acme.io"));

    // Verify `nonexistent/../golden-parent/nested` target-inside-source traversal is rejected!
    let sneaky_spec = ForkSpec {
        fork_id: "nested".to_string(),
        source_dir: golden_parent.to_string_lossy().into_owned(),
        target_root: workspace
            .path()
            .join("nonexistent/../golden-parent")
            .to_string_lossy()
            .into_owned(),
        backend: StorageBackendPreference::Auto,
        mask_pii: false,
        mask_salt: "e2e-salt".to_string(),
        virtual_time_offset_sec: 0,
        db_port: None,
        egress_stub_endpoint: None,
    };
    assert!(engine.fork_create(sneaky_spec).is_err());

    // 4. Start sealed Outbound Egress Stub Server + Base-A, Base-B, Safe Candidate, and Broken Candidate
    let stub_body = br#"{"amount":1000}"#;
    let egress_stub = start_egress_stub_server(
        "127.0.0.1:0".parse().unwrap(),
        vec![OutboundCall {
            target_origin: "https://api.stripe.com".to_string(),
            method: "POST".to_string(),
            path_and_query: "/v1/tax/quote".to_string(),
            request_body_sha256: mf_protocol::sha256_hex(stub_body),
            status: 200,
            response_headers: BTreeMap::from([(
                "content-type".to_string(),
                "application/json".to_string(),
            )]),
            response_body_utf8: r#"{"tax_cents":85}"#.to_string(),
        }],
    )
    .await
    .unwrap();
    let egress_origin = format!("http://{}", egress_stub.local_addr());

    let (base_a_addr, stop_a) = spawn_mock_app_server("base_a", egress_origin.clone(), 3).await;
    let (base_b_addr, stop_b) = spawn_mock_app_server("base_b", egress_origin.clone(), 3).await;
    let (cand_ok_addr, stop_ok) =
        spawn_mock_app_server("candidate_safe", egress_origin.clone(), 3).await;
    let (cand_bad_addr, stop_bad) =
        spawn_mock_app_server("candidate_broken", egress_origin.clone(), 9).await;

    // 5. Record live production traffic through RecordingProxy (verifying Authorization header redaction)
    let recorder = start_recording_proxy(
        "127.0.0.1:0".parse().unwrap(),
        format!("http://{base_a_addr}"),
        true,
    )
    .await
    .unwrap();
    {
        let stream = tokio::net::TcpStream::connect(recorder.local_addr())
            .await
            .unwrap();
        let io = TokioIo::new(stream);
        let (mut sender, conn) = hyper::client::conn::http1::handshake(io).await.unwrap();
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let req = Request::builder()
            .method("GET")
            .uri("/api/checkout")
            .header("host", recorder.local_addr().to_string())
            .header("authorization", "Bearer secret-prod-jwt")
            .body(Full::new(Bytes::new()))
            .unwrap();
        let resp = sender.send_request(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let _ = resp.into_body().collect().await.unwrap();
    }
    let corpus = recorder.snapshot_corpus("checkout-prod");
    recorder.shutdown();
    assert_eq!(corpus.exchanges.len(), 1);
    assert!(corpus.exchanges[0].inbound_request.headers["authorization"]
        .starts_with("REDACTED-SHA256:"));

    // 6. Run live Tri-Fork Proof (Base-A vs Base-B vs Safe Candidate)
    let lock_proof = Some(DbLockProof {
        migration_files_applied: 1,
        max_access_exclusive_ms: 12,
        max_allowed_lock_ms: 250,
        blocked_queries_observed: 0,
        passed: true,
    });
    let tri_ok = run_trifork_proof_live(
        &corpus,
        &format!("http://{base_a_addr}"),
        &format!("http://{base_b_addr}"),
        &format!("http://{cand_ok_addr}"),
        &engine.config().replay,
        lock_proof.clone(),
    )
    .await
    .unwrap();
    assert!(tri_ok.passed);
    assert_eq!(tri_ok.breaking_deltas, 0);
    assert!(tri_ok
        .auto_masked_noise_paths
        .contains(&"$.request_id".to_string()));
    assert!(tri_ok
        .auto_masked_noise_paths
        .contains(&"$.generated_at".to_string()));
    assert!(egress_stub.matched_calls() >= 4);

    // 7. Run live Deterministic Browser CDP Proof over WebSockets
    let ws_base = spawn_mock_cdp_browser("Checkout Total: $10.85", 0xAA).await;
    let ws_cand = spawn_mock_cdp_browser("Checkout Total: $10.85", 0xAA).await;
    let browser_policy = BrowserPolicyConfig {
        routes: vec!["/checkout".to_string()],
        ..Default::default()
    };
    let browser_ok = prove_routes_over_ws(
        &browser_policy,
        &ws_base,
        None,
        &ws_cand,
        &format!("http://{base_a_addr}"),
        &format!("http://{cand_ok_addr}"),
        BTreeMap::new(),
        1_764_250_000_000,
    )
    .await
    .unwrap();
    assert!(browser_ok.passed);
    assert_eq!(browser_ok.pixel_identical_routes, 1);
    assert_eq!(
        browser_ok.route_proofs[0].verdict,
        FlakeVerdict::DeterministicPass
    );

    // 8. Score an OpenTofu plan + lint SQL migrations + evaluate Gate + sign DSSE SOC 2 receipt
    let raw_plan = r#"{
      "format_version": "1.2",
      "terraform_version": "1.9.0-OpenTofu",
      "resource_changes": [
        {
          "address": "aws_sqs_queue.tax_events",
          "type": "aws_sqs_queue",
          "change": { "actions": ["create"], "before": null, "after": {} }
        }
      ]
    }"#;
    let iac_ok = engine.plan_score(raw_plan).unwrap();
    assert_eq!(iac_ok.engine, "opentofu");
    assert_eq!(iac_ok.risk_floor, RiskLevel::Low);

    let sql_ok = lint_migrations_dir(&repo_root.join("migrations")).unwrap();
    assert!(sql_ok.passed);

    // Verify self-approval is BLOCKED including case-insensitive / `@`-prefixed handles (SOC 2 CC8.1)
    let self_approved_bundle = ProofBundleInput {
        repo: "acme/checkout".to_string(),
        pr_number: Some(42),
        base_commit: "1111111".to_string(),
        candidate_commit: "2222222".to_string(),
        change_category: None,
        environment: Some("production".to_string()),
        triggering_actor: "agent-claude".to_string(),
        approving_actor: Some("@Agent-Claude".to_string()),
        tri_fork: Some(tri_ok.clone()),
        browser: Some(browser_ok.clone()),
        iac: Some(iac_ok.clone()),
        sql_lint: Some(sql_ok.clone()),
        external_signals: Vec::new(),
    };
    let (self_dec, _, _) = engine.prove_evaluate(self_approved_bundle.clone()).unwrap();
    assert_eq!(self_dec.action, GateAction::BlockedSelfApproval);

    // Verify distinct human approval succeeds, produces idempotent PR comment, and verifies DSSE!
    let mut approved_bundle = self_approved_bundle;
    approved_bundle.approving_actor = Some("sara-reviewer".to_string());
    let (dec_ok, receipt_ok, comment_md) = engine.prove_evaluate(approved_bundle.clone()).unwrap();
    assert_eq!(dec_ok.action, GateAction::AutoMergeAllowed);
    assert!(comment_md.starts_with(PROOF_COMMENT_MARKER));
    assert!(engine
        .receipt_verify(&receipt_ok, &engine.public_key_hex())
        .unwrap());

    // Verify outer receipt metadata tampering (`receipt_id`) is cryptographically rejected!
    let mut tampered_receipt = receipt_ok.clone();
    tampered_receipt.receipt_id = "rcpt-0000000000000000".to_string();
    assert!(!engine
        .receipt_verify(&tampered_receipt, &engine.public_key_hex())
        .unwrap());

    // Verify single-comment in-place upsert plan & GitHub Check-Run payload
    let existing = vec![
        (101u64, "Looks interesting".to_string()),
        (202u64, format!("{PROOF_COMMENT_MARKER}\nold proof summary")),
    ];
    assert_eq!(
        plan_pr_comment_upsert(&existing, &comment_md),
        CommentUpsertPlan::Update {
            comment_id: 202,
            body: comment_md.clone()
        }
    );
    let check_payload = build_check_run_payload(&approved_bundle, &dec_ok, &comment_md);
    assert_eq!(check_payload["conclusion"], "success");

    // 9. Verify Broken Candidate (field removal + price tampering + N+1 SQL jump) is BLOCKED!
    let tri_bad = run_trifork_proof_live(
        &corpus,
        &format!("http://{base_a_addr}"),
        &format!("http://{base_b_addr}"),
        &format!("http://{cand_bad_addr}"),
        &engine.config().replay,
        lock_proof,
    )
    .await
    .unwrap();
    assert!(!tri_bad.passed);
    assert!(tri_bad.breaking_deltas >= 2);

    // 10. Smoke-test the compiled `makefast` CLI binary (`status --json` & `receipt-verify`)
    let receipt_path = workspace.path().join("receipt.json");
    fs::write(
        &receipt_path,
        serde_json::to_string_pretty(&receipt_ok).unwrap(),
    )
    .unwrap();

    let bin = env!("CARGO_BIN_EXE_makefast");
    let status_out = Command::new(bin)
        .args(["--root", repo_root.to_str().unwrap(), "--json", "status"])
        .output()
        .expect("run makefast status");
    assert!(status_out.status.success());
    let status_json: serde_json::Value = serde_json::from_slice(&status_out.stdout).unwrap();
    assert_eq!(status_json["project"], "acme-checkout");
    assert_eq!(status_json["active_forks"].as_array().unwrap().len(), 1);

    let verify_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "receipt-verify",
            receipt_path.to_str().unwrap(),
        ])
        .output()
        .expect("run makefast receipt-verify");
    assert!(verify_out.status.success());

    let _ = stop_a.send(());
    let _ = stop_b.send(());
    let _ = stop_ok.send(());
    let _ = stop_bad.send(());
    egress_stub.shutdown();
}
