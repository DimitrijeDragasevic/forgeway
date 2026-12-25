//! Cumulative E2E Integration Test #6 (`Subsystems 1 + 2 + 3 + 4 + 5 + 6` together).
//!
//! Verifies all 6 merged subsystems operating as one coherent enterprise platform:
//! 1. **S1 (`fw-telemetry`)**: OTLP Telemetry Gateway ingests failing `checkout-api` spans,
//!    evaluates generated Perses SLO rules, transitions an alarm to `Firing`, and produces
//!    the CLI warning banner.
//! 2. **S6 (`fw-ui` TUI)**: `render_snapshot_with_alarms_headless` renders the prominent
//!    `[ALARM FIRING]` top banner across `forgeway tui --once`.
//! 3. **S3 (`fw-fork` + `fw-replay`) & S5 (`fw-agent`)**: Creates a CoW fork of a SQLite WAL
//!    database with PII/secret masking preserving PK/FK joins, runs a live macOS Seatbelt
//!    network-denied sandboxed agent fix inside the fork, and proves SQLite migrations under
//!    concurrent reader workload + Tri-Fork live replay.
//! 4. **S4 (`fw-browser`)**: Spawns stock headless Chrome/Chromium and proves zero-pixel
//!    visual determinism across baseline and candidate HTTP routes.
//! 5. **S6 (`fw-ui` Interactive Web Console + PWA)**: Serves air-gapped console with Bearer
//!    auth & loopback Origin CSRF protection, acknowledges the firing alarm, subscribes a
//!    PWA Web Push endpoint, and records `@principal-sre`'s PR #601 human approval.
//! 6. **S6 (`fw-forge-mcp` 16-Tool MCP `2026-07-28`)**: Serves Bearer-protected Streamable
//!    HTTP MCP with all 16 platform tools (`status_snapshot`, `alarm_list`, `stack_audit`,
//!    `prove_evaluate`), emitting signed audit entries via `.with_tool_observer(...)`.
//! 7. **S2 (`fw-gate` + `fw-forge-mcp`) & S6 (`fw-control` OIDC + `/openapi.json` + `/api/v1/audit` + `fw-worker`)**:
//!    Runs OIDC-authenticated Control Plane (`EdDSA` JWT), serves OpenAPI `3.1.0`, receives
//!    HMAC-verified GitHub webhook, dispatches Ed25519-signed job envelope to outbound
//!    `ClusterAgentWorker`, runs AI Review Council + Gate picking up the Console's human
//!    approval (`AutoMergeAllowed`), posts proof + squash-merges on mock GitHub REST API,
//!    and cryptographically verifies every `SignedActionAuditEntry` across Console, MCP,
//!    and Control Plane surfaces!

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fs;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use chrono::Utc;
use fw_agent::{default_host_sandbox_backend, run_command_in_sandbox};
use fw_browser::{discover_chromium_binary, prove_routes_with_live_browser};
use fw_cli::ForgewayEngine;
use fw_control::{
    mint_eddsa_oidc_jwt, verify_action_audit_entry, AuditListResponse, AuditSurface,
    ControlPlaneConfig, ControlPlaneServer, OidcConfig, OidcTokenClaims,
};
use fw_forge_mcp::{
    ForgewayPlatformExtensions, GitHubRestAdapter, McpServer, PROOF_COMMENT_MARKER,
};
use fw_fork::{mask_sqlite_file, ShadowMasker};
use fw_gate::{lint_sql_migrations, ReceiptSigner};
use fw_protocol::{
    BrowserPolicyConfig, ForgewayConfig, ForgewayOperations, ForkSpec, GateAction, HttpMessage,
    ProofBundleInput, RecordedExchange, ReplayCorpus, StorageBackendPreference,
};
use fw_replay::{prove_sqlite_migrations_under_replay, run_trifork_proof_live};
use fw_telemetry::{
    generate_service_observability, AlarmEngine, AlarmState, TelemetryGatewayServer,
};
use fw_ui::{
    render_snapshot_with_alarms_headless, start_interactive_ui_server, ConsoleExtendedSnapshot,
    InteractiveConsoleHandler, TuiTab,
};
use fw_worker::{ClusterAgentWorker, WorkerConfig};
use hmac::{Hmac, Mac};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use rusqlite::Connection;
use serde_json::{json, Value};
use sha2::Sha256;
use tokio::net::{TcpListener, TcpStream};

type HmacSha256 = Hmac<Sha256>;

async fn raw_http_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, String) {
    let stream = TcpStream::connect(addr)
        .await
        .expect("connect to local HTTP server");
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("hyper HTTP/1.1 handshake");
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
        .expect("build HTTP request");

    let resp = sender.send_request(req).await.expect("send HTTP request");
    let status = resp.status().as_u16();
    let resp_bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect HTTP response body")
        .to_bytes();
    (status, String::from_utf8_lossy(&resp_bytes).into_owned())
}

async fn spawn_checkout_route_server(
    html: &'static str,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind checkout route server");
    let addr = listener.local_addr().expect("local addr");
    let handle = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let svc = service_fn(move |req: Request<hyper::body::Incoming>| async move {
                    if req.uri().path() == "/api/checkout" {
                        Ok::<_, Infallible>(
                            Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/json")
                                .header("x-fw-sql-queries", "1")
                                .body(Full::new(Bytes::from_static(
                                    br#"{"total_cents":14900,"status":"ok"}"#,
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

async fn spawn_mock_github_forge() -> (
    String,
    Arc<Mutex<Vec<(String, String)>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock GitHub REST API");
    let addr = listener.local_addr().expect("mock GitHub addr");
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
                            .expect("lock mock github calls")
                            .push((method.as_str().to_string(), path.clone()));

                        let (code, val) = match (method, path.as_str()) {
                            (Method::GET, p) if p.contains("/comments") => (200u16, json!([])),
                            (Method::POST, p) if p.contains("/comments") => (
                                201u16,
                                json!({
                                    "id": 990601,
                                    "html_url": "https://github.example/acme/checkout/issues/601#issuecomment-990601"
                                }),
                            ),
                            (Method::POST, p) if p.contains("/check-runs") => (
                                201u16,
                                json!({
                                    "id": 880601,
                                    "html_url": "https://github.example/acme/checkout/runs/880601"
                                }),
                            ),
                            (Method::PUT, p) if p.ends_with("/merge") => (
                                200u16,
                                json!({
                                    "merged": true,
                                    "sha": "601601abcdef6016",
                                    "message": "Pull Request successfully merged"
                                }),
                            ),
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
async fn cumulative_s1_to_s6_oidc_audit_interactive_console_16_tool_mcp_sandbox_db_and_chrome() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let repo_root = temp.path().join("checkout-platform");
    fs::create_dir_all(repo_root.join("migrations")).expect("create migrations dir");

    let cfg = ForgewayConfig::named("checkout-api");
    fs::write(
        repo_root.join("forgeway.toml"),
        cfg.to_toml_pretty().expect("serialize forgeway.toml"),
    )
    .expect("write forgeway.toml");

    let engine = Arc::new(ForgewayEngine::open_or_default(&repo_root).expect("open engine"));

    // =========================================================================
    // 1. S1 (`fw-telemetry`): Ingest failing OTLP spans -> trigger Firing alarm
    // =========================================================================
    let obs_bundle =
        generate_service_observability(engine.config(), &["checkout-api".to_string()], 0.99, 250.0);
    assert!(!obs_bundle.dashboards.is_empty());
    let alarm_engine = Arc::new(AlarmEngine::with_rules(
        Arc::clone(engine.alarm_store()),
        obs_bundle.alert_rules.clone(),
    ));
    let telemetry_gw = Arc::new(TelemetryGatewayServer::with_alarm_engine(
        Arc::clone(engine.telemetry_store()),
        Arc::clone(&alarm_engine),
    ));
    let gw_handle = telemetry_gw
        .start_http_server("127.0.0.1:0".parse().expect("addr"))
        .await
        .expect("start telemetry gateway");

    let mut span_items = Vec::new();
    for idx in 0..20 {
        let is_err = idx < 6;
        span_items.push(json!({
            "traceId": format!("6600000000000000000000000000{:04x}", idx),
            "spanId": format!("000000000000{:04x}", idx + 1),
            "name": "POST /api/checkout",
            "startTimeUnixNano": "1764250000000000000",
            "endTimeUnixNano": if is_err { "1764250000420000000" } else { "1764250000040000000" },
            "status": { "code": if is_err { 2 } else { 1 } }
        }));
    }
    let otlp_payload = serde_json::to_vec(&json!({
        "resourceSpans": [{
            "resource": {
                "attributes": [
                    { "key": "service.name", "value": { "stringValue": "checkout-api" } }
                ]
            },
            "scopeSpans": [{ "spans": span_items }]
        }]
    }))
    .expect("serialize OTLP traces");

    let (otlp_status, _) = raw_http_request(
        gw_handle.local_addr(),
        "POST",
        "/v1/traces",
        &[("Content-Type", "application/json")],
        &otlp_payload,
    )
    .await;
    assert_eq!(otlp_status, 200);

    let active_alarms = engine
        .alarm_store()
        .list_active_alarms()
        .expect("list active alarms");
    assert!(!active_alarms.is_empty(), "expected firing SLO alarm");
    assert_eq!(active_alarms[0].state, AlarmState::Firing);
    let firing_alarm_id = active_alarms[0].alarm_id.clone();
    assert!(engine
        .active_alarm_banner()
        .expect("CLI alarm banner")
        .contains("checkout-api"));

    // =========================================================================
    // 2. S6 (`fw-ui` TUI): Render headless TUI frame with `[ALARM FIRING]` banner
    // =========================================================================
    let snap = engine.dashboard_snapshot().expect("dashboard snapshot");
    let tui_frame =
        render_snapshot_with_alarms_headless(&snap, &active_alarms, TuiTab::Overview, 120, 32)
            .expect("render TUI headless with alarms");
    assert!(
        tui_frame.contains("[ALARM FIRING]") && tui_frame.contains("checkout-api"),
        "expected `[ALARM FIRING]` banner in TUI output, got:\n{tui_frame}"
    );

    // =========================================================================
    // 3. S3 (`fw-fork` + `fw-replay`) & S5 (`fw-agent` live Seatbelt sandbox)
    // =========================================================================
    let prod_data_dir = temp.path().join("prod-data");
    fs::create_dir_all(&prod_data_dir).expect("create prod data dir");
    let prod_db_path = prod_data_dir.join("orders.db");
    {
        let conn = Connection::open(&prod_db_path).expect("open prod SQLite");
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA foreign_keys=ON;
             CREATE TABLE customers (
                 email TEXT PRIMARY KEY,
                 stripe_secret TEXT NOT NULL
             );
             CREATE TABLE orders (
                 id INTEGER PRIMARY KEY,
                 customer_email TEXT NOT NULL REFERENCES customers(email),
                 cents INTEGER NOT NULL
             );
             INSERT INTO customers (email, stripe_secret)
             VALUES ('vip.buyer@corp.io', 'sk_live_prod_secret_998877665544');
             INSERT INTO orders (id, customer_email, cents)
             VALUES (1, 'vip.buyer@corp.io', 14900);",
        )
        .expect("seed prod SQLite");
    }
    fs::write(prod_data_dir.join("handler.py"), "DISCOUNT_DIVISOR = 0\n")
        .expect("write broken handler");

    let forks_root = temp.path().join("cow-forks");
    fs::create_dir_all(&forks_root).expect("create forks root");
    let fork_handle = engine
        .fork_create(ForkSpec {
            fork_id: "fork-s6-repro".to_string(),
            source_dir: prod_data_dir.to_string_lossy().into_owned(),
            target_root: forks_root.to_string_lossy().into_owned(),
            backend: StorageBackendPreference::Auto,
            mask_pii: false,
            mask_salt: "s6-cumulative-salt".to_string(),
            virtual_time_offset_sec: 0,
            db_port: None,
            egress_stub_endpoint: None,
        })
        .expect("create CoW fork");

    let forked_db = std::path::PathBuf::from(&fork_handle.fork_dir).join("orders.db");
    let masker = ShadowMasker::new("s6-cumulative-salt");
    let mask_stats = mask_sqlite_file(&forked_db, &masker).expect("mask SQLite DB");
    assert!(mask_stats.fields_masked >= 2);

    {
        let fconn = Connection::open(&forked_db).expect("open forked DB");
        let joined: i64 = fconn
            .query_row(
                "SELECT COUNT(*) FROM orders o JOIN customers c ON o.customer_email = c.email",
                [],
                |r| r.get(0),
            )
            .expect("check FK join preserved");
        assert_eq!(joined, 1);
        let raw_dump: String = fconn
            .query_row(
                "SELECT email || ':' || stripe_secret FROM customers LIMIT 1",
                [],
                |r| r.get(0),
            )
            .expect("read masked row");
        assert!(!raw_dump.contains("vip.buyer@corp.io"));
        assert!(!raw_dump.contains("sk_live_"));
    }

    // Run live Seatbelt network-denied sandbox inside the fork to patch handler.py
    let mut caller_env = BTreeMap::new();
    caller_env.insert(
        "PATH".to_string(),
        std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string()),
    );
    caller_env.insert(
        "AWS_SECRET_ACCESS_KEY".to_string(),
        "SUPER_SECRET_AWS_KEY_DO_NOT_LEAK".to_string(),
    );
    let fork_worktree = std::path::PathBuf::from(&fork_handle.fork_dir);
    let sandbox_cmd = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        "test -z \"$AWS_SECRET_ACCESS_KEY\" && printf 'DISCOUNT_DIVISOR = 100\\n' > handler.py && echo PATCHED_OK"
            .to_string(),
    ];
    let sb_exec = run_command_in_sandbox(
        default_host_sandbox_backend(),
        &fork_worktree,
        &sandbox_cmd,
        &caller_env,
        Duration::from_secs(15),
    )
    .await
    .expect("run command inside OS sandbox");
    assert!(
        sb_exec.succeeded(),
        "sandbox stderr: {}",
        sb_exec.stderr_utf8
    );
    assert!(sb_exec.stdout_utf8.contains("PATCHED_OK"));
    assert_eq!(
        fs::read_to_string(fork_worktree.join("handler.py")).expect("read patched handler"),
        "DISCOUNT_DIVISOR = 100\n"
    );

    let mig_sql = vec![(
        "20261128_idx_orders_cents.sql".to_string(),
        "SET LOCAL lock_timeout = '200ms';\nCREATE INDEX CONCURRENTLY idx_orders_cents ON orders (cents);\n"
            .to_string(),
    )];
    let sql_lint_report = lint_sql_migrations(&mig_sql);
    let workload = vec!["SELECT cents FROM orders WHERE cents >= 1000;".to_string()];
    let db_mig_proof =
        prove_sqlite_migrations_under_replay(&forked_db, &mig_sql, &workload, 200, 2)
            .await
            .expect("prove SQLite migrations under live reader workload");
    assert!(db_mig_proof.db_lock_proof.passed);

    // =========================================================================
    // 4. S3 + S4 (`fw-replay` Tri-Fork + `fw-browser` Live Headless Chrome)
    // =========================================================================
    let html = "<!doctype html><html><body style='margin:0;background:#0f172a;color:#38bdf8;font-family:sans-serif'><h1>Checkout Total: $149.00</h1></body></html>";
    let (base_a_addr, base_a_task) = spawn_checkout_route_server(html).await;
    let (base_b_addr, base_b_task) = spawn_checkout_route_server(html).await;
    let (cand_addr, cand_task) = spawn_checkout_route_server(html).await;

    let steady_corpus = ReplayCorpus {
        corpus_id: "checkout-s6-steady".to_string(),
        created_at_utc: "2026-11-28T05:10:00Z".to_string(),
        pii_scrubbed: true,
        exchanges: vec![RecordedExchange {
            exchange_id: "ex-s6-1".to_string(),
            recorded_at_utc: "2026-11-28T05:10:00Z".to_string(),
            inbound_request: HttpMessage {
                method: Some("GET".to_string()),
                path: Some("/api/checkout".to_string()),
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
    let tri_fork_report = run_trifork_proof_live(
        &steady_corpus,
        &format!("http://{base_a_addr}"),
        &format!("http://{base_b_addr}"),
        &format!("http://{cand_addr}"),
        &engine.config().replay,
        Some(db_mig_proof.db_lock_proof),
    )
    .await
    .expect("run Tri-Fork live proof");
    assert!(tri_fork_report.passed);

    assert!(
        discover_chromium_binary(None).is_some(),
        "expected Chrome/Chromium binary on host"
    );
    let bpol = BrowserPolicyConfig {
        viewport_width: 800,
        viewport_height: 600,
        routes: vec!["/".to_string()],
        ..Default::default()
    };
    let browser_proof = prove_routes_with_live_browser(
        &bpol,
        &format!("http://{base_a_addr}"),
        &format!("http://{cand_addr}"),
        BTreeMap::new(),
        1_764_250_000_000,
    )
    .await
    .expect("prove routes with live headless Chrome");
    assert!(browser_proof.passed);
    assert_eq!(browser_proof.true_regressions, 0);

    // =========================================================================
    // 5. S6 (`fw-ui` Interactive Console + PWA): Bearer auth, CSRF, Ack & Approve
    // =========================================================================
    let ui_handler: Arc<dyn InteractiveConsoleHandler> =
        Arc::clone(&engine) as Arc<dyn InteractiveConsoleHandler>;
    let ui_handle = start_interactive_ui_server(
        "127.0.0.1:0".parse().expect("ui bind"),
        ui_handler,
        Some("console-s6-token".to_string()),
    )
    .await
    .expect("start interactive UI server");

    // Missing Bearer token -> 401
    let (unauth_ui_status, _) = raw_http_request(
        ui_handle.local_addr(),
        "GET",
        "/api/extended-snapshot",
        &[],
        &[],
    )
    .await;
    assert_eq!(unauth_ui_status, 401);

    // Cross-origin CSRF attempt -> 403
    let (csrf_status, _) = raw_http_request(
        ui_handle.local_addr(),
        "POST",
        "/api/actions/ack-alarm",
        &[
            ("Authorization", "Bearer console-s6-token"),
            ("Origin", "https://attacker.example"),
            ("Content-Type", "application/json"),
        ],
        br#"{"alarm_id":"x","actor":"mallory"}"#,
    )
    .await;
    assert_eq!(csrf_status, 403);

    // Valid extended snapshot -> sees firing alarm & Perses dashboards
    let (ext_status, ext_body) = raw_http_request(
        ui_handle.local_addr(),
        "GET",
        "/api/extended-snapshot",
        &[("Authorization", "Bearer console-s6-token")],
        &[],
    )
    .await;
    assert_eq!(ext_status, 200);
    let ext_snap: ConsoleExtendedSnapshot =
        serde_json::from_str(&ext_body).expect("parse ConsoleExtendedSnapshot");
    assert_eq!(ext_snap.active_alarms.len(), 1);
    assert_eq!(ext_snap.active_alarms[0].state, AlarmState::Firing);
    assert!(!ext_snap.dashboards.is_empty());

    let ui_origin_ip = format!("http://{}", ui_handle.local_addr());
    let ui_origin_localhost = format!("http://localhost:{}", ui_handle.local_addr().port());

    // Acknowledge firing alarm from the interactive console
    let ack_body = serde_json::to_vec(&json!({
        "alarm_id": firing_alarm_id,
        "actor": "@oncall-alice"
    }))
    .expect("serialize ack request");
    let (ack_status, ack_resp_body) = raw_http_request(
        ui_handle.local_addr(),
        "POST",
        "/api/actions/ack-alarm",
        &[
            ("Authorization", "Bearer console-s6-token"),
            ("Origin", &ui_origin_ip),
            ("Content-Type", "application/json"),
        ],
        &ack_body,
    )
    .await;
    assert_eq!(ack_status, 200, "ack failed: {ack_resp_body}");
    let ack_val: Value = serde_json::from_str(&ack_resp_body).expect("parse ack response");
    assert_eq!(ack_val["acknowledged"], true);

    // Register PWA Web Push subscription
    let push_body = serde_json::to_vec(&json!({
        "endpoint": "https://push.internal/sub/alice-macbook",
        "p256dh": "BEl62iUYgUivxIkv69yViEuiBIa-Ib9-SkvMeAtA3LFgDzkrxZJjSgSnfckjBJuBkr3qBUYIHBQFLXYp5Nksh8U",
        "auth": "tBHItJI5svbpez7KI4CCXg"
    }))
    .expect("serialize push subscription");
    let (push_status, _) = raw_http_request(
        ui_handle.local_addr(),
        "POST",
        "/api/push/subscribe",
        &[
            ("Authorization", "Bearer console-s6-token"),
            ("Origin", &ui_origin_localhost),
            ("Content-Type", "application/json"),
        ],
        &push_body,
    )
    .await;
    assert_eq!(push_status, 200);

    // Approve PR #601 via Interactive Console (`@principal-sre`)
    let approve_body = serde_json::to_vec(&json!({
        "repo": "acme/checkout",
        "pr_number": 601,
        "commit_sha": "601601abcdef6016",
        "actor": "@principal-sre",
        "approved": true
    }))
    .expect("serialize PR approval");
    let (appr_status, _) = raw_http_request(
        ui_handle.local_addr(),
        "POST",
        "/api/actions/approve-pr",
        &[
            ("Authorization", "Bearer console-s6-token"),
            ("Origin", &ui_origin_ip),
            ("Content-Type", "application/json"),
        ],
        &approve_body,
    )
    .await;
    assert_eq!(appr_status, 200);

    // Destroy temporary CoW fork via Interactive Console
    let destroy_body = serde_json::to_vec(&json!({ "fork_id": "fork-s6-repro" })).expect("json");
    let (destroy_status, _) = raw_http_request(
        ui_handle.local_addr(),
        "POST",
        "/api/actions/destroy-fork",
        &[
            ("Authorization", "Bearer console-s6-token"),
            ("Origin", &ui_origin_ip),
            ("Content-Type", "application/json"),
        ],
        &destroy_body,
    )
    .await;
    assert_eq!(destroy_status, 200);

    // =========================================================================
    // 6. S6 (`fw-forge-mcp`): Bearer-protected 16-tool MCP `2026-07-28` server
    // =========================================================================
    let ext_ref: Arc<dyn ForgewayPlatformExtensions> =
        Arc::clone(&engine) as Arc<dyn ForgewayPlatformExtensions>;
    let audit_engine = Arc::clone(&engine);
    let mcp_server = Arc::new(
        McpServer::new(Arc::clone(&engine))
            .with_platform_extensions(ext_ref)
            .with_bearer_token("mcp-s6-secret")
            .with_tool_observer(move |ev| {
                let _ = audit_engine.record_audit(
                    AuditSurface::Mcp,
                    "claude-code-mcp",
                    &format!("mcp.{}", ev.tool_name),
                    &ev.tool_name,
                    ev.succeeded,
                    &json!({ "args": ev.arguments_json }),
                );
            }),
    );
    let mcp_handle = mcp_server
        .start_http_server("127.0.0.1:0".parse().expect("mcp bind"))
        .await
        .expect("start MCP HTTP server");

    // Unauthenticated MCP call -> 401
    let list_rpc = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list"
    }))
    .expect("jsonrpc");
    let (mcp_unauth, _) = raw_http_request(
        mcp_handle.local_addr(),
        "POST",
        "/mcp",
        &[("Content-Type", "application/json")],
        &list_rpc,
    )
    .await;
    assert_eq!(mcp_unauth, 401);

    // Authenticated `tools/list` -> all 16 tools present
    let (mcp_list_status, mcp_list_body) = raw_http_request(
        mcp_handle.local_addr(),
        "POST",
        "/mcp",
        &[
            ("Authorization", "Bearer mcp-s6-secret"),
            ("Content-Type", "application/json"),
        ],
        &list_rpc,
    )
    .await;
    assert_eq!(mcp_list_status, 200);
    let mcp_list_val: Value = serde_json::from_str(&mcp_list_body).expect("parse MCP tools/list");
    let tools_arr = mcp_list_val["result"]["tools"]
        .as_array()
        .expect("tools array");
    assert_eq!(
        tools_arr.len(),
        25,
        "expected all 25 platform + oracle MCP tools"
    );

    for (req_id, tool_name, args) in [
        (2, "stack_audit", json!({})),
        (3, "alarm_list", json!({ "active_only": true })),
        (4, "status_snapshot", json!({})),
    ] {
        let call_rpc = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "tools/call",
            "params": {
                "name": tool_name,
                "arguments": args
            }
        }))
        .expect("serialize tools/call");
        let (st, body) = raw_http_request(
            mcp_handle.local_addr(),
            "POST",
            "/mcp",
            &[
                ("Authorization", "Bearer mcp-s6-secret"),
                ("Content-Type", "application/json"),
            ],
            &call_rpc,
        )
        .await;
        assert_eq!(st, 200);
        let parsed: Value = serde_json::from_str(&body).expect("parse MCP call result");
        assert_eq!(
            parsed["result"]["isError"], false,
            "MCP tool {tool_name} failed: {body}"
        );
    }

    // =========================================================================
    // 7. S2 + S6 (`fw-control` OIDC + `/openapi.json` + VPC Worker + `/api/v1/audit` + GitHub Merge)
    // =========================================================================
    let idp_signer = ReceiptSigner::from_seed_bytes([0x66; 32]);
    let oidc_cfg = OidcConfig::eddsa(
        "https://idp.acme.internal",
        "forgeway-control-plane",
        idp_signer.public_key_hex(),
    );
    let cp_server = Arc::new(
        ControlPlaneServer::new(
            Arc::clone(engine.job_queue()),
            engine.store_arc(),
            Arc::new(engine.cluster_job_signer()),
            ControlPlaneConfig {
                webhook_secret: Some(b"gh-webhook-s6-secret".to_vec()),
                agent_bearer_token: Some("vpc-agent-s6-token".to_string()),
            },
        )
        .with_oidc_config(oidc_cfg)
        .with_audit_store(Arc::clone(engine.audit_store()), engine.signer().clone()),
    );
    let cp_handle = Arc::clone(&cp_server)
        .start_http_server("127.0.0.1:0".parse().expect("cp bind"))
        .await
        .expect("start ControlPlaneServer");

    // Verify OpenAPI 3.1.0 document
    let (oa_status, oa_body) =
        raw_http_request(cp_handle.local_addr(), "GET", "/openapi.json", &[], &[]).await;
    assert_eq!(oa_status, 200);
    let oa_json: Value = serde_json::from_str(&oa_body).expect("parse openapi.json");
    assert_eq!(oa_json["openapi"], "3.1.0");
    assert!(oa_json["paths"]["/api/v1/audit"].is_object());

    // Dispatch signed GitHub webhook -> claim & execute via outbound ClusterAgentWorker
    let gh_payload = serde_json::to_vec(&json!({
        "action": "opened",
        "number": 601,
        "repository": { "full_name": "acme/checkout" },
        "pull_request": {
            "number": 601,
            "head": { "sha": "601601abcdef6016", "ref": "fix/discount-divisor" },
            "base": { "sha": "ba5e60100001", "ref": "main" },
            "user": { "login": "forgeway-bot" }
        }
    }))
    .expect("serialize github webhook");
    let mut mac = HmacSha256::new_from_slice(b"gh-webhook-s6-secret").expect("hmac");
    mac.update(&gh_payload);
    let gh_sig = format!("sha256={}", hex::encode(mac.finalize().into_bytes()));

    let (wh_status, _) = raw_http_request(
        cp_handle.local_addr(),
        "POST",
        "/webhooks/github",
        &[
            ("X-GitHub-Event", "pull_request"),
            ("X-GitHub-Delivery", "delivery-s6-601"),
            ("X-Hub-Signature-256", &gh_sig),
            ("Content-Type", "application/json"),
        ],
        &gh_payload,
    )
    .await;
    assert_eq!(wh_status, 202);

    let worker = ClusterAgentWorker::new(
        WorkerConfig {
            worker_id: "vpc-worker-s6".to_string(),
            control_plane_origin: format!("http://{}", cp_handle.local_addr()),
            agent_bearer_token: "vpc-agent-s6-token".to_string(),
            pinned_control_plane_pubkey_hex: cp_server.public_key_hex(),
            work_root: temp.path().join("vpc-worker-root"),
            forgeway_config: engine.config().clone(),
        },
        engine.signer().clone(),
        engine.store_arc(),
    )
    .expect("create ClusterAgentWorker");
    let worker_outcome = worker
        .poll_and_execute_once()
        .await
        .expect("poll and execute signed job")
        .expect("expected pending job");
    assert!(worker_outcome.envelope_verified && worker_outcome.succeeded);

    // Evaluate PR #601 with AI Review Council (automatically resolving Console's `@principal-sre` approval!)
    let proof_bundle = ProofBundleInput {
        repo: "acme/checkout".to_string(),
        pr_number: Some(601),
        base_commit: "ba5e60100001".to_string(),
        candidate_commit: "601601abcdef6016".to_string(),
        change_category: Some("bugfix".to_string()),
        environment: Some("production".to_string()),
        triggering_actor: "forgeway-bot".to_string(),
        approving_actor: None,
        tri_fork: Some(tri_fork_report),
        browser: Some(browser_proof),
        iac: None,
        sql_lint: Some(sql_lint_report),
        external_signals: Vec::new(),
    };

    let diff_patch =
        "--- a/handler.py\n+++ b/handler.py\n@@ -1 +1 @@\n-DISCOUNT_DIVISOR = 0\n+DISCOUNT_DIVISOR = 100\n";
    let (decision, receipt, council, changelog_entry, comment_md) = engine
        .prove_evaluate_with_council(
            proof_bundle.clone(),
            Some(diff_patch),
            "Fix zero discount divisor and index orders.cents",
            "Prevent checkout 500s that triggered firing SLO alarm",
        )
        .expect("prove_evaluate_with_council");

    assert!(council.passed);
    assert_eq!(
        decision.action,
        GateAction::AutoMergeAllowed,
        "Console human approval by @principal-sre must unlock Ask-mode gate: {:?}",
        decision
    );
    assert!(comment_md.starts_with(PROOF_COMMENT_MARKER));
    assert_eq!(changelog_entry.approval_source, "console");
    assert!(engine
        .receipt_verify(&receipt, &engine.public_key_hex())
        .expect("verify DSSE receipt"));
    assert!(engine
        .changelog_verify(&changelog_entry, &engine.public_key_hex())
        .expect("verify signed changelog"));

    // Post proof comment, Check Run, and squash-merge on mock GitHub REST API
    let (gh_api_base, gh_calls, gh_mock_task) = spawn_mock_github_forge().await;
    let gh_adapter = GitHubRestAdapter::new(gh_api_base, "ghs_s6_installation_token", "fw-s6")
        .expect("create GitHubRestAdapter");
    let _ = gh_adapter
        .upsert_pr_proof_comment("acme/checkout", 601, &comment_md)
        .await
        .expect("upsert GitHub proof comment");
    let check_id = gh_adapter
        .publish_check_run("acme/checkout", &proof_bundle, &decision, &comment_md)
        .await
        .expect("publish GitHub check run");
    assert_eq!(check_id, 880601);
    assert!(gh_adapter
        .merge_pull_request_if_allowed(
            "acme/checkout",
            601,
            "fix(checkout): guard discount divisor (#601)",
            &decision,
        )
        .await
        .expect("squash-merge PR #601"));
    assert_eq!(gh_calls.lock().expect("lock calls").len(), 4);

    // Verify `/api/v1/audit` rejects unauthenticated & `alg: none` JWTs, and serves signed entries for valid EdDSA JWT
    let (audit_unauth, _) =
        raw_http_request(cp_handle.local_addr(), "GET", "/api/v1/audit", &[], &[]).await;
    assert_eq!(audit_unauth, 401);

    let (audit_alg_none, _) = raw_http_request(
        cp_handle.local_addr(),
        "GET",
        "/api/v1/audit",
        &[(
            "Authorization",
            "Bearer eyJhbGciOiJub25lIiwidHlwIjoiSldUIn0.eyJpc3MiOiJodHRwczovL2lkcC5hY21lLmludGVybmFsIiwic3ViIjoiYWxpY2UiLCJhdWQiOiJtYWtlZmFzdC1jb250cm9sLXBsYW5lIiwiZXhwIjo5OTk5OTk5OTk5fQ.sig",
        )],
        &[],
    )
    .await;
    assert_eq!(audit_alg_none, 401);

    let now_ts = Utc::now().timestamp();
    let valid_jwt = mint_eddsa_oidc_jwt(
        &idp_signer,
        &OidcTokenClaims {
            iss: "https://idp.acme.internal".to_string(),
            sub: "secops-auditor@acme.io".to_string(),
            aud: json!("forgeway-control-plane"),
            exp: now_ts + 600,
            iat: Some(now_ts),
            nbf: Some(now_ts - 5),
            email: Some("secops-auditor@acme.io".to_string()),
            roles: vec!["security_auditor".to_string()],
        },
    )
    .expect("mint EdDSA OIDC JWT");

    let (audit_ok_status, audit_ok_body) = raw_http_request(
        cp_handle.local_addr(),
        "GET",
        "/api/v1/audit?limit=100",
        &[("Authorization", &format!("Bearer {valid_jwt}"))],
        &[],
    )
    .await;
    assert_eq!(
        audit_ok_status, 200,
        "audit response failed: {audit_ok_body}"
    );
    let audit_resp: AuditListResponse =
        serde_json::from_str(&audit_ok_body).expect("parse AuditListResponse");
    assert_eq!(
        audit_resp.principal.as_ref().map(|p| p.subject.as_str()),
        Some("secops-auditor@acme.io")
    );
    assert!(
        audit_resp.entries.len() >= 8,
        "expected signed audit entries across Console, MCP, and ControlPlane, got {}",
        audit_resp.entries.len()
    );

    let mut saw_console = false;
    let mut saw_mcp = false;
    let mut saw_control_plane = false;
    for entry in &audit_resp.entries {
        match entry.surface {
            AuditSurface::Console => saw_console = true,
            AuditSurface::Mcp => saw_mcp = true,
            AuditSurface::ControlPlane => saw_control_plane = true,
            _ => {}
        }
        assert!(
            verify_action_audit_entry(entry, &engine.public_key_hex())
                .expect("verify audit entry signature"),
            "tamper-evident Ed25519 signature verification failed for {:?}",
            entry
        );
    }
    assert!(
        saw_console && saw_mcp && saw_control_plane,
        "expected audit coverage across Console ({saw_console}), MCP ({saw_mcp}), and ControlPlane ({saw_control_plane})"
    );

    // Clean shutdown of all live background servers
    gw_handle.shutdown().await;
    ui_handle.shutdown().await;
    mcp_handle.shutdown().await;
    cp_handle.shutdown().await;
    base_a_task.abort();
    base_b_task.abort();
    cand_task.abort();
    gh_mock_task.abort();
}
