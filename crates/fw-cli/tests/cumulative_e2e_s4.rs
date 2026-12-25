//! Cumulative E2E Integration Test #4 (`S1` + `S2` + `S3` + `S4` + Core Foundation):
//! Proves how Subsystem 1 (`fw-telemetry`: OTLP gateway, Alarms, AWS S3 emulator),
//! Subsystem 2 (`fw-forge-mcp` + `fw-gate`: Live GitHub REST adapter, AI Review Council,
//! Signed Change Log, Slack `v0` HMAC approval), Subsystem 3 (`fw-fork` + `fw-gate` +
//! `fw-replay`: SQLite CoW fork PII masking + live concurrent SQL migration lock proof),
//! and Subsystem 4 (`fw-browser`: Real Headless Chrome Process Supervisor, Pure-Rust PNG
//! RGBA Decoder & Visual Diff Heatmap, Multi-Step User Session Replay, and Playwright TS
//! Export) work together end-to-end!

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use fw_browser::{
    decode_png_to_rgba, discover_chromium_binary, prove_routes_with_live_browser,
    render_visual_diff_png, replay_user_session, BrowserSessionStep, BrowserSupervisor, CdpClient,
    RecordedBrowserSession,
};
use fw_cli::ForgewayEngine;
use fw_forge_mcp::{
    parse_slack_interaction_payload, GitHubRestAdapter, PrApprovalRecord, PROOF_COMMENT_MARKER,
};
use fw_gate::lint_sql_migrations;
use fw_protocol::{
    BrowserPolicyConfig, FlakeVerdict, ForgewayOperations, ForkSpec, GateAction, HttpMessage,
    ProofBundleInput, RecordedExchange, ReplayCorpus, StorageBackendPreference,
};
use fw_replay::{prove_sqlite_migrations_under_replay, run_trifork_proof_live};
use fw_telemetry::{AwsEmulatorServer, SpanRecord, TelemetryGatewayServer};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use rusqlite::Connection;
use serde_json::{json, Value};
use tokio::net::TcpListener;

async fn spawn_fullstack_storefront(
    db_path: PathBuf,
    aws_addr: SocketAddr,
    otel_addr: SocketAddr,
    button_hex_color: &'static str,
    variant: &'static str,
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
                    let db = db_path.clone();
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req: Request<hyper::body::Incoming>| {
                            let db = db.clone();
                            async move {
                                let path = req.uri().path().to_string();
                                let db_clone = db.clone();
                                let subtotal_cents: i64 = tokio::task::spawn_blocking(move || {
                                    let conn = Connection::open(&db_clone).unwrap();
                                    conn.query_row(
                                        "SELECT COALESCE(SUM(price_cents), 0) FROM cart_items",
                                        [],
                                        |r| r.get(0),
                                    )
                                    .unwrap()
                                })
                                .await
                                .unwrap();

                                // Read S3 promo config from AwsEmulatorServer (S1)
                                let mut discount_cents = 0i64;
                                if let Ok(s3_stream) = tokio::net::TcpStream::connect(aws_addr).await {
                                    if let Ok((mut s3_sender, s3_conn)) =
                                        hyper::client::conn::http1::handshake(TokioIo::new(s3_stream)).await
                                    {
                                        tokio::spawn(async move { let _ = s3_conn.await; });
                                        let s3_req = Request::builder()
                                            .method("GET")
                                            .uri("/promos/save10.json")
                                            .header("host", aws_addr.to_string())
                                            .body(Full::new(Bytes::new()))
                                            .unwrap();
                                        if let Ok(s3_resp) = s3_sender.send_request(s3_req).await {
                                            if let Ok(col) = s3_resp.into_body().collect().await {
                                                let v: Value =
                                                    serde_json::from_slice(&col.to_bytes()).unwrap_or_default();
                                                discount_cents = v["discount_cents"].as_i64().unwrap_or(0);
                                            }
                                        }
                                    }
                                }

                                // Emit OTLP span to TelemetryGatewayServer (S1)
                                let span = SpanRecord {
                                    trace_id: format!("tr-s4-{variant}"),
                                    span_id: format!("sp-s4-{variant}"),
                                    service_name: "storefront-web".to_string(),
                                    operation_name: format!("GET {path}"),
                                    http_route: Some(path.clone()),
                                    status_code: 200,
                                    duration_ms: 6.0,
                                    is_error: false,
                                    attributes: BTreeMap::new(),
                                    recorded_at_utc: "2026-11-28T04:30:00Z".to_string(),
                                };
                                if let Ok(ot_stream) = tokio::net::TcpStream::connect(otel_addr).await {
                                    if let Ok((mut ot_sender, ot_conn)) =
                                        hyper::client::conn::http1::handshake(TokioIo::new(ot_stream)).await
                                    {
                                        tokio::spawn(async move { let _ = ot_conn.await; });
                                        let ot_req = Request::builder()
                                            .method("POST")
                                            .uri("/v1/traces")
                                            .header("host", otel_addr.to_string())
                                            .header("content-type", "application/json")
                                            .body(Full::new(Bytes::from(serde_json::to_vec(&vec![span]).unwrap())))
                                            .unwrap();
                                        let _ = ot_sender.send_request(ot_req).await;
                                    }
                                }

                                match path.as_str() {
                                    "/api/cart" => {
                                        let body = json!({
                                            "req_id": format!("id-{variant}"),
                                            "subtotal_cents": subtotal_cents,
                                            "discount_cents": discount_cents,
                                            "final_cents": subtotal_cents - discount_cents,
                                        });
                                        Ok::<_, Infallible>(
                                            Response::builder()
                                                .status(StatusCode::OK)
                                                .header("content-type", "application/json")
                                                .header("x-fw-sql-queries", "1")
                                                .body(Full::new(Bytes::from(body.to_string())))
                                                .unwrap(),
                                        )
                                    }
                                    _ => {
                                        let final_cents = subtotal_cents - discount_cents;
                                        let html = format!(
                                            "<!DOCTYPE html><html><head><meta charset=\"utf-8\">\
                                             <style>\
                                               body {{ margin:0; padding:32px; background:#0f172a; color:#f8fafc; font-family:monospace; }}\
                                               #apply-btn {{ background:{button_hex_color}; color:#fff; border:none; padding:16px 28px; font-size:18px; }}\
                                             </style></head><body>\
                                               <h1>Storefront Checkout</h1>\
                                               <div id=\"subtotal\">Subtotal: {subtotal_cents}</div>\
                                               <input id=\"promo\" value=\"\" />\
                                               <button id=\"apply-btn\" onclick=\"document.getElementById('final-total').textContent = 'Final: ' + ({final_cents}) + ' (' + document.getElementById('promo').value + ')';\">Apply Promo</button>\
                                               <div id=\"final-total\">Final: {subtotal_cents}</div>\
                                             </body></html>"
                                        );
                                        Ok::<_, Infallible>(
                                            Response::builder()
                                                .status(StatusCode::OK)
                                                .header("content-type", "text/html; charset=utf-8")
                                                .body(Full::new(Bytes::from(html)))
                                                .unwrap(),
                                        )
                                    }
                                }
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

#[derive(Default)]
struct GhS4State {
    comments: Vec<(u64, String)>,
    merged: Vec<u64>,
}

async fn spawn_s4_github(
    state: Arc<Mutex<GhS4State>>,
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
                    let st = Arc::clone(&state);
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req: Request<hyper::body::Incoming>| {
                            let st = Arc::clone(&st);
                            async move {
                                let method = req.method().clone();
                                let path = req.uri().path().to_string();
                                let body_bytes = req.into_body().collect().await.unwrap().to_bytes();
                                let mut g = st.lock().unwrap();
                                let (code, val) = match (method, path.as_str()) {
                                    (Method::GET, "/repos/acme/storefront/issues/99/comments") => {
                                        let arr: Vec<Value> = g.comments.iter().map(|(id, b)| json!({ "id": id, "body": b })).collect();
                                        (200u16, Value::Array(arr))
                                    }
                                    (Method::POST, "/repos/acme/storefront/issues/99/comments") => {
                                        let v: Value = serde_json::from_slice(&body_bytes).unwrap();
                                        let id = 2000 + g.comments.len() as u64 + 1;
                                        g.comments.push((id, v["body"].as_str().unwrap_or_default().to_string()));
                                        (201u16, json!({ "id": id, "body": v["body"] }))
                                    }
                                    (Method::POST, "/repos/acme/storefront/check-runs") => {
                                        (201u16, json!({ "id": 4001 }))
                                    }
                                    (Method::PUT, "/repos/acme/storefront/pulls/99/merge") => {
                                        g.merged.push(99);
                                        (200u16, json!({ "merged": true }))
                                    }
                                    _ => (404u16, json!({ "error": path })),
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
            }
        }
    });
    (addr, tx)
}

#[tokio::test]
async fn cumulative_s1_s2_s3_s4_fullstack_sqlite_aws_otel_live_chrome_session_and_github_merge() {
    let temp = tempfile::tempdir().unwrap();
    let repo_root = temp.path().join("storefront-web");
    fs::create_dir_all(&repo_root).unwrap();
    let bin = env!("CARGO_BIN_EXE_forgeway");

    // 1. Initialize workspace in `ask` mode
    let init_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "init",
            "--name",
            "storefront-web",
            "--mode",
            "ask",
        ])
        .output()
        .unwrap();
    assert!(init_out.status.success());
    let engine = Arc::new(ForgewayEngine::open_or_default(&repo_root).unwrap());

    // 2. Seed Golden Parent SQLite DB (`storefront.db`) with PII + cart items
    let golden_dir = temp.path().join("golden-storefront");
    fs::create_dir_all(&golden_dir).unwrap();
    {
        let conn = Connection::open(golden_dir.join("storefront.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE cart_items (
                 id INTEGER PRIMARY KEY,
                 buyer_email TEXT NOT NULL,
                 price_cents INTEGER NOT NULL
             );
             CREATE INDEX idx_cart_buyer ON cart_items(buyer_email);
             INSERT INTO cart_items (id, buyer_email, price_cents)
                 VALUES (1, 'shopper@acme.io', 3000), (2, 'shopper@acme.io', 2000);",
        )
        .unwrap();
    }

    let fork_root = engine.state_dir().join("forks");
    fs::create_dir_all(&fork_root).unwrap();
    for fid in ["s4-base-a", "s4-base-b", "cand-safe", "cand-bad-css"] {
        engine
            .fork_create(ForkSpec {
                fork_id: fid.to_string(),
                source_dir: golden_dir.to_string_lossy().into_owned(),
                target_root: fork_root.to_string_lossy().into_owned(),
                backend: StorageBackendPreference::Auto,
                mask_pii: true,
                mask_salt: "s4-salt".to_string(),
                virtual_time_offset_sec: 0,
                db_port: None,
                egress_stub_endpoint: None,
            })
            .unwrap();
    }

    // Run S3 live concurrent migration proof on `cand-safe/storefront.db`
    let mig_files = vec![(
        "001_price_idx.sql".to_string(),
        "SET LOCAL lock_timeout = '200ms';\nCREATE INDEX CONCURRENTLY idx_cart_price ON cart_items (price_cents);\n".to_string(),
    )];
    let sql_lint_rep = lint_sql_migrations(&mig_files);
    assert!(sql_lint_rep.passed);
    let live_mig = prove_sqlite_migrations_under_replay(
        &fork_root.join("cand-safe/storefront.db"),
        &mig_files,
        &[
            "SELECT id, price_cents FROM cart_items WHERE buyer_email = 'x@masked.invalid'"
                .to_string(),
        ],
        250,
        2,
    )
    .await
    .unwrap();
    assert!(live_mig.db_lock_proof.passed);

    // 3. Boot S1 (`AwsEmulatorServer` + `TelemetryGatewayServer`) + Fullstack Storefront Servers
    let aws_emu = Arc::new(AwsEmulatorServer::new());
    let aws_handle = aws_emu
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    {
        let s = tokio::net::TcpStream::connect(aws_handle.local_addr())
            .await
            .unwrap();
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(s))
            .await
            .unwrap();
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let _ = sender
            .send_request(
                Request::builder()
                    .method("PUT")
                    .uri("/promos")
                    .header("host", aws_handle.local_addr().to_string())
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let s2 = tokio::net::TcpStream::connect(aws_handle.local_addr())
            .await
            .unwrap();
        let (mut sender2, conn2) = hyper::client::conn::http1::handshake(TokioIo::new(s2))
            .await
            .unwrap();
        tokio::spawn(async move {
            let _ = conn2.await;
        });
        let _ = sender2
            .send_request(
                Request::builder()
                    .method("PUT")
                    .uri("/promos/save10.json")
                    .header("host", aws_handle.local_addr().to_string())
                    .header("content-type", "application/json")
                    .body(Full::new(Bytes::from_static(br#"{"discount_cents":500}"#)))
                    .unwrap(),
            )
            .await
            .unwrap();
    }

    let gw = Arc::new(TelemetryGatewayServer::new(Arc::clone(
        engine.telemetry_store(),
    )));
    let gw_handle = gw
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();

    let (ba_addr, stop_ba) = spawn_fullstack_storefront(
        fork_root.join("s4-base-a/storefront.db"),
        aws_handle.local_addr(),
        gw_handle.local_addr(),
        "#22c55e",
        "ba",
    )
    .await;
    let (bb_addr, stop_bb) = spawn_fullstack_storefront(
        fork_root.join("s4-base-b/storefront.db"),
        aws_handle.local_addr(),
        gw_handle.local_addr(),
        "#22c55e",
        "bb",
    )
    .await;
    let (cand_ok_addr, stop_cand_ok) = spawn_fullstack_storefront(
        fork_root.join("cand-safe/storefront.db"),
        aws_handle.local_addr(),
        gw_handle.local_addr(),
        "#22c55e",
        "cand_ok",
    )
    .await;
    let (cand_bad_addr, stop_cand_bad) = spawn_fullstack_storefront(
        fork_root.join("cand-bad-css/storefront.db"),
        aws_handle.local_addr(),
        gw_handle.local_addr(),
        "#ef4444",
        "cand_bad",
    )
    .await;

    // 4. Run Tri-Fork HTTP API Proof on `/api/cart`
    let corpus = ReplayCorpus {
        corpus_id: "storefront-cart".to_string(),
        created_at_utc: "2026-11-28T04:30:00Z".to_string(),
        pii_scrubbed: true,
        exchanges: vec![RecordedExchange {
            exchange_id: "ex-cart-1".to_string(),
            recorded_at_utc: "2026-11-28T04:30:00Z".to_string(),
            inbound_request: HttpMessage {
                method: Some("GET".to_string()),
                path: Some("/api/cart".to_string()),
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
    let tri_ok = run_trifork_proof_live(
        &corpus,
        &format!("http://{ba_addr}"),
        &format!("http://{bb_addr}"),
        &format!("http://{cand_ok_addr}"),
        &engine.config().replay,
        Some(live_mig.db_lock_proof.clone()),
    )
    .await
    .unwrap();
    assert!(tri_ok.passed);

    // 5. Run Subsystem 4: Real Supervised Headless Chrome Session Replay + PNG RGBA Pixel Proof!
    let browser_policy = BrowserPolicyConfig {
        viewport_width: 800,
        viewport_height: 600,
        routes: vec!["/checkout".to_string()],
        ..Default::default()
    };

    let session = RecordedBrowserSession {
        session_id: "checkout-promo-flow".to_string(),
        seed: browser_policy.seed,
        fixed_epoch_ms: 1_764_250_000_000,
        viewport: (800, 600),
        steps: vec![
            BrowserSessionStep::Navigate {
                path: "/checkout".to_string(),
            },
            BrowserSessionStep::Fill {
                selector: "#promo".to_string(),
                value: "SAVE10".to_string(),
            },
            BrowserSessionStep::Click {
                selector: "#apply-btn".to_string(),
            },
            BrowserSessionStep::AssertText {
                selector: "#final-total".to_string(),
                expected_substring: "Final: 4500 (SAVE10)".to_string(),
            },
            BrowserSessionStep::Screenshot {
                label: "checkout-applied".to_string(),
            },
        ],
        recorded_network: Vec::new(),
    };

    // Verify CLI Playwright `.spec.ts` exporter
    let session_json_path = temp.path().join("session.json");
    let spec_ts_path = temp.path().join("checkout.spec.ts");
    fs::write(
        &session_json_path,
        serde_json::to_string_pretty(&session).unwrap(),
    )
    .unwrap();
    let pw_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "browser-export-playwright",
            session_json_path.to_str().unwrap(),
            "--out",
            spec_ts_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(pw_out.status.success());
    let spec_ts = fs::read_to_string(&spec_ts_path).unwrap();
    assert!(spec_ts.contains("@playwright/test"));
    assert!(spec_ts.contains("#apply-btn"));

    assert!(
        discover_chromium_binary(None).is_some(),
        "expected Google Chrome / Chromium binary on host for live E2E browser test"
    );

    // Replay multi-step interactive session on real Headless Chrome & verify pure-Rust PNG RGBA decode!
    let mut sup = BrowserSupervisor::spawn(None, (800, 600)).await.unwrap();
    let cdp = CdpClient::connect(sup.page_ws_url()).await.unwrap();
    let session_rep = replay_user_session(
        &cdp,
        &format!("http://{cand_ok_addr}"),
        &session,
        &browser_policy,
    )
    .await
    .unwrap();
    assert!(session_rep.passed);
    assert_eq!(session_rep.captures.len(), 1);
    let decoded_shot = decode_png_to_rgba(&session_rep.captures[0].screenshot_bytes).unwrap();
    assert_eq!(
        decoded_shot.rgba.len(),
        (decoded_shot.width * decoded_shot.height * 4) as usize
    );
    drop(cdp);
    sup.shutdown().await;

    // Prove Base vs Safe Candidate (`0` differing pixels!) AND Base vs Bad CSS Candidate (`>0` differing pixels!)
    let browser_ok = prove_routes_with_live_browser(
        &browser_policy,
        &format!("http://{ba_addr}"),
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

    let browser_bad = prove_routes_with_live_browser(
        &browser_policy,
        &format!("http://{ba_addr}"),
        &format!("http://{cand_bad_addr}"),
        BTreeMap::new(),
        1_764_250_000_000,
    )
    .await
    .unwrap();
    assert!(!browser_bad.passed);
    assert_eq!(browser_bad.true_regressions, 1);
    assert!(browser_bad.route_proofs[0].diff_pixels > 0);

    // Also verify visual diff heatmap PNG encoder round-trips cleanly!
    let (hm_diff, hm_png) = render_visual_diff_png(
        2,
        1,
        &[0, 200, 0, 255, 10, 10, 10, 255],
        &[200, 0, 0, 255, 10, 10, 10, 255],
    )
    .unwrap();
    assert_eq!(hm_diff, 1);
    assert_eq!(decode_png_to_rgba(&hm_png).unwrap().width, 2);

    // 6. Feed ALL 4 Subsystems (Telemetry + Forge/Slack/AI-Council + Live DB Lock + Live Chrome Pixel Proof)
    //    into unified PR #99 evaluation & GitHub merge!
    let slack_cb = json!({
        "type": "block_actions",
        "user": { "username": "frontend-lead" },
        "actions": [{
            "action_id": "approve_pr",
            "action_ts": "1764292000.1",
            "value": json!({ "repo": "acme/storefront", "pr_number": 99, "commit_sha": "sha99" }).to_string()
        }]
    })
    .to_string();
    engine
        .store()
        .record_pr_approval(&PrApprovalRecord::from_slack_decision(
            &parse_slack_interaction_payload(slack_cb.as_bytes()).unwrap(),
        ))
        .unwrap();

    let bundle = ProofBundleInput {
        repo: "acme/storefront".to_string(),
        pr_number: Some(99),
        base_commit: "base99".to_string(),
        candidate_commit: "sha99".to_string(),
        change_category: Some("feature".to_string()),
        environment: Some("production".to_string()),
        triggering_actor: "dev-ui".to_string(),
        approving_actor: None,
        tri_fork: Some(tri_ok),
        browser: Some(browser_ok),
        iac: None,
        sql_lint: Some(sql_lint_rep),
        external_signals: Vec::new(),
    };

    let (dec, rcpt, council, chg, comment_md) = engine
        .prove_evaluate_with_council(
            bundle.clone(),
            None,
            "Add cart price index and verify checkout promo flow",
            "Full-stack backend + SQLite + live Chrome pixel proof",
        )
        .unwrap();
    assert!(council.passed);
    assert_eq!(dec.action, GateAction::AutoMergeAllowed);
    assert!(comment_md.starts_with(PROOF_COMMENT_MARKER));
    assert!(comment_md.contains("`1/1` pixel-identical"));
    assert!(engine
        .receipt_verify(&rcpt, &engine.public_key_hex())
        .unwrap());
    assert!(engine
        .changelog_verify(&chg, &engine.public_key_hex())
        .unwrap());

    let gh_state = Arc::new(Mutex::new(GhS4State::default()));
    let (gh_addr, stop_gh) = spawn_s4_github(Arc::clone(&gh_state)).await;
    let gh = GitHubRestAdapter::new(format!("http://{gh_addr}"), "tok", "fw-s4").unwrap();
    let _ = gh
        .upsert_pr_proof_comment("acme/storefront", 99, &comment_md)
        .await
        .unwrap();
    assert!(gh
        .merge_pull_request_if_allowed("acme/storefront", 99, "Merge #99", &dec)
        .await
        .unwrap());
    assert_eq!(gh_state.lock().unwrap().merged, vec![99]);

    gw_handle.shutdown().await;
    aws_handle.shutdown().await;
    let _ = stop_ba.send(());
    let _ = stop_bb.send(());
    let _ = stop_cand_ok.send(());
    let _ = stop_cand_bad.send(());
    let _ = stop_gh.send(());
}
