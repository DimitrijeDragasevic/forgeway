//! Cumulative E2E Integration Test #3 (`S1` + `S2` + `S3` + Core Foundation):
//! Proves how Subsystem 1 (`mf-telemetry`: OTLP gateway, Alarms, AWS S3 emulator),
//! Subsystem 2 (`mf-forge-mcp` + `mf-gate`: Live GitHub REST adapter, AI Review Council,
//! Signed Change Log, Slack `v0` HMAC interactive approval), and Subsystem 3 (`mf-fork` +
//! `mf-gate` + `mf-replay`: Real SQLite relational PII masking on CoW forks, post-fork
//! connection reset retry, `pgroll`/`gh-ost` expand-contract governance, and live concurrent
//! SQL migration lock & `EXPLAIN QUERY PLAN` regression prover) work together end-to-end!

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_cli::MakefastEngine;
use mf_forge_mcp::{
    compute_slack_signature, parse_slack_interaction_payload, GitHubRestAdapter, PrApprovalRecord,
    PROOF_COMMENT_MARKER,
};
use mf_fork::{connect_with_fork_retry, fork_object_storage_dir, ShadowMasker};
use mf_gate::{
    evaluate_migration_governance, generate_ghost_command_plan, generate_pgroll_migration_plan,
    lint_sql_migrations,
};
use mf_protocol::{
    ForkSpec, GateAction, HttpMessage, MakefastOperations, ProofBundleInput, RecordedExchange,
    ReplayCorpus, StorageBackendPreference,
};
use mf_replay::{prove_sqlite_migrations_under_replay, run_trifork_proof_live};
use mf_telemetry::{AwsEmulatorServer, SpanRecord, TelemetryGatewayServer};
use rusqlite::Connection;
use serde_json::{json, Value};
use tokio::net::TcpListener;

async fn spawn_sqlite_backed_checkout_server(
    db_path: PathBuf,
    s3_addr: SocketAddr,
    otel_addr: SocketAddr,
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
                                // Query real forked SQLite DB for joined customer+order count!
                                let db_clone = db.clone();
                                let joined_orders: i64 = tokio::task::spawn_blocking(move || {
                                    let conn = Connection::open(&db_clone).unwrap();
                                    conn.query_row(
                                        "SELECT COALESCE(SUM(o.total_cents), 0)
                                         FROM orders o
                                         INNER JOIN customers c ON c.email = o.customer_email",
                                        [],
                                        |r| r.get(0),
                                    )
                                    .unwrap()
                                })
                                .await
                                .unwrap();

                                // Read S3 tax config from AwsEmulatorServer (S1)
                                let s3_stream = tokio::net::TcpStream::connect(s3_addr).await.unwrap();
                                let (mut s3_sender, s3_conn) =
                                    hyper::client::conn::http1::handshake(TokioIo::new(s3_stream))
                                        .await
                                        .unwrap();
                                tokio::spawn(async move { let _ = s3_conn.await; });
                                let s3_req = Request::builder()
                                    .method("GET")
                                    .uri("/configs/tax.json")
                                    .header("host", s3_addr.to_string())
                                    .body(Full::new(Bytes::new()))
                                    .unwrap();
                                let s3_resp = s3_sender.send_request(s3_req).await.unwrap();
                                let s3_bytes = s3_resp.into_body().collect().await.unwrap().to_bytes();
                                let s3_val: Value = serde_json::from_slice(&s3_bytes).unwrap_or_default();
                                let vat_bps = s3_val["vat_bps"].as_i64().unwrap_or(0);

                                // Emit OTLP span to TelemetryGatewayServer (S1)
                                let span = SpanRecord {
                                    trace_id: format!("tr-{variant}"),
                                    span_id: format!("sp-{variant}"),
                                    service_name: "ledger-api".to_string(),
                                    operation_name: format!("GET {path}"),
                                    http_route: Some(path.clone()),
                                    status_code: 200,
                                    duration_ms: 8.5,
                                    is_error: false,
                                    attributes: BTreeMap::new(),
                                    recorded_at_utc: "2026-11-28T04:15:00Z".to_string(),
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

                                let payload = match variant {
                                    "base_a" => json!({
                                        "trace_nonce": "nonce-a-1",
                                        "joined_total_cents": joined_orders,
                                        "vat_bps": vat_bps,
                                    }),
                                    "base_b" => json!({
                                        "trace_nonce": "nonce-b-2",
                                        "joined_total_cents": joined_orders,
                                        "vat_bps": vat_bps,
                                    }),
                                    _ => json!({
                                        "trace_nonce": "nonce-cand-3",
                                        "joined_total_cents": joined_orders,
                                        "vat_bps": vat_bps,
                                        "indexed_fast_path": true,
                                    }),
                                };

                                Ok::<_, Infallible>(
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .header("content-type", "application/json")
                                        .header("x-mf-sql-queries", "2")
                                        .body(Full::new(Bytes::from(payload.to_string())))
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

#[derive(Default)]
struct MiniGhState {
    comments: Vec<(u64, String)>,
    merged: Vec<u64>,
}

async fn spawn_mini_github(
    state: Arc<Mutex<MiniGhState>>,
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
                                let mut guard = st.lock().unwrap();
                                let (code, val) = match (method, path.as_str()) {
                                    (Method::GET, "/repos/acme/ledger/issues/77/comments") => {
                                        let arr: Vec<Value> = guard
                                            .comments
                                            .iter()
                                            .map(|(id, b)| json!({ "id": id, "body": b }))
                                            .collect();
                                        (200u16, Value::Array(arr))
                                    }
                                    (Method::POST, "/repos/acme/ledger/issues/77/comments") => {
                                        let v: Value = serde_json::from_slice(&body_bytes).unwrap();
                                        let id = 1000 + guard.comments.len() as u64 + 1;
                                        guard.comments.push((id, v["body"].as_str().unwrap_or_default().to_string()));
                                        (201u16, json!({ "id": id, "body": v["body"] }))
                                    }
                                    (Method::PATCH, p) if p.starts_with("/repos/acme/ledger/issues/comments/") => {
                                        let id: u64 = p.rsplit('/').next().unwrap().parse().unwrap();
                                        let v: Value = serde_json::from_slice(&body_bytes).unwrap();
                                        let b = v["body"].as_str().unwrap_or_default().to_string();
                                        for c in &mut guard.comments {
                                            if c.0 == id { c.1 = b.clone(); }
                                        }
                                        (200u16, json!({ "id": id, "body": b }))
                                    }
                                    (Method::POST, "/repos/acme/ledger/check-runs") => {
                                        (201u16, json!({ "id": 3001 }))
                                    }
                                    (Method::PUT, "/repos/acme/ledger/pulls/77/merge") => {
                                        guard.merged.push(77);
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
async fn cumulative_s1_s2_s3_live_db_fork_masking_migration_lock_proof_telemetry_and_forge() {
    let temp = tempfile::tempdir().unwrap();
    let repo_root = temp.path().join("ledger-api");
    fs::create_dir_all(repo_root.join("migrations")).unwrap();
    let bin = env!("CARGO_BIN_EXE_makefast");

    // 1. Initialize repo in `ask` mode
    let init_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "init",
            "--name",
            "ledger-api",
            "--mode",
            "ask",
        ])
        .output()
        .unwrap();
    assert!(init_out.status.success());
    let engine = Arc::new(MakefastEngine::open_or_default(&repo_root).unwrap());

    // 2. Seed Golden Parent with a REAL relational SQLite database (PK/FK on email + raw PII + Stripe key)
    let golden_parent = temp.path().join("golden-ledger");
    fs::create_dir_all(&golden_parent).unwrap();
    let parent_db_path = golden_parent.join("ledger.db");
    {
        let conn = Connection::open(&parent_db_path).unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE customers (
                 id INTEGER PRIMARY KEY,
                 email TEXT NOT NULL UNIQUE,
                 api_secret TEXT NOT NULL
             );
             CREATE TABLE orders (
                 id INTEGER PRIMARY KEY,
                 customer_email TEXT NOT NULL REFERENCES customers(email),
                 total_cents INTEGER NOT NULL
             );
             CREATE INDEX idx_orders_customer_email ON orders(customer_email);
             INSERT INTO customers (id, email, api_secret)
                 VALUES (1, 'vip@acme.io', 'sk_live_prod_secret_999999');
             INSERT INTO orders (id, customer_email, total_cents)
                 VALUES (101, 'vip@acme.io', 4500), (102, 'vip@acme.io', 5500);",
        )
        .unwrap();
    }

    // Also seed object storage bucket directory for CoW environment data cloning (S3)
    let obj_source = temp.path().join("obj-source");
    fs::create_dir_all(obj_source.join("invoices")).unwrap();
    fs::write(
        obj_source.join("invoices/inv1.meta"),
        "x-amz-security-token: secret-sts-tok\ncustomer: vip@acme.io\n",
    )
    .unwrap();
    let obj_target = temp.path().join("obj-fork");
    let masker = ShadowMasker::new("s3-obj-salt");
    let obj_rep = fork_object_storage_dir(
        &obj_source,
        &obj_target,
        StorageBackendPreference::Auto,
        Some(&masker),
    )
    .unwrap();
    assert_eq!(obj_rep.buckets_cloned, 1);
    assert!(obj_rep.secrets_scrubbed >= 1);

    // 3. Create 3 CoW Forks (`s3-base-a`, `s3-base-b`, `cand-77`): verify relational SQLite PII masking preserves FK joins!
    let fork_root = engine.state_dir().join("forks");
    fs::create_dir_all(&fork_root).unwrap();
    for fid in ["s3-base-a", "s3-base-b", "cand-77"] {
        engine
            .fork_create(ForkSpec {
                fork_id: fid.to_string(),
                source_dir: golden_parent.to_string_lossy().into_owned(),
                target_root: fork_root.to_string_lossy().into_owned(),
                backend: StorageBackendPreference::Auto,
                mask_pii: true,
                mask_salt: "s3-fk-salt".to_string(),
                virtual_time_offset_sec: 0,
                db_port: None,
                egress_stub_endpoint: None,
            })
            .unwrap();
    }

    let cand_db = fork_root.join("cand-77/ledger.db");
    {
        // Verify post-fork stale connection retry (`measurements/restore-network`: 1 retry fixes reset!)
        let attempt_counter = AtomicUsize::new(0);
        let conn_outcome = connect_with_fork_retry(|| {
            let n = attempt_counter.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Err("connection reset by peer after fork restore".to_string())
            } else {
                Connection::open(&cand_db).map_err(|e| e.to_string())
            }
        })
        .unwrap();
        assert_eq!(conn_outcome.attempts, 2);
        assert_eq!(conn_outcome.stale_resets_recovered, 1);

        let conn = conn_outcome.connection;
        let raw_vip_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM customers WHERE email = 'vip@acme.io' OR api_secret LIKE '%sk_live_%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            raw_vip_count, 0,
            "forked SQLite DB must scrub raw PII & Stripe secrets!"
        );

        let joined_sum: i64 = conn
            .query_row(
                "SELECT SUM(o.total_cents) FROM orders o INNER JOIN customers c ON c.email = o.customer_email",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            joined_sum, 10_000,
            "FK join across customers.email = orders.customer_email must remain 100% intact!"
        );
    }

    // Verify Golden Parent SQLite DB was NEVER mutated!
    {
        let parent_conn = Connection::open(&parent_db_path).unwrap();
        let unmasked: i64 = parent_conn
            .query_row(
                "SELECT COUNT(*) FROM customers WHERE email = 'vip@acme.io'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(unmasked, 1);
    }

    // 4. Test Expand-Contract Governance (`pgroll` + `gh-ost`) & Live Concurrent SQL Migration Prover!
    let unsafe_rename_sql = "ALTER TABLE orders RENAME COLUMN total_cents TO amount_cents;";
    let gov_bad = evaluate_migration_governance(&[(
        "001_unsafe_rename.sql".to_string(),
        unsafe_rename_sql.to_string(),
    )]);
    assert!(!gov_bad.passed);
    assert!(gov_bad.requires_expand_contract);
    let pgroll_spec =
        generate_pgroll_migration_plan("001_expand_rename", unsafe_rename_sql).unwrap();
    assert!(pgroll_spec.requires_two_phase_rollout);
    let ghost_plan = generate_ghost_command_plan(
        "127.0.0.1",
        "ledger",
        "orders",
        "ADD COLUMN tax_cents INT",
        25,
    );
    assert!(ghost_plan.command_line().contains("gh-ost"));

    // Verify destructive index drop is caught by live `EXPLAIN QUERY PLAN` regression prover!
    let bad_fork_db = temp.path().join("bad_drop_idx.db");
    fs::copy(&cand_db, &bad_fork_db).unwrap();
    let bad_mig_proof = prove_sqlite_migrations_under_replay(
        &bad_fork_db,
        &[(
            "002_drop_idx.sql".to_string(),
            "DROP INDEX idx_orders_customer_email;".to_string(),
        )],
        &[
            "SELECT id, total_cents FROM orders WHERE customer_email = 'test@masked.invalid'"
                .to_string(),
        ],
        250,
        4,
    )
    .await
    .unwrap();
    assert!(!bad_mig_proof.db_lock_proof.passed);
    assert!(!bad_mig_proof.plan_regressions.is_empty());

    // Now run SAFE migration on `cand-77/ledger.db` under live concurrent reader load!
    let safe_mig_sql = "SET LOCAL lock_timeout = '200ms';\nCREATE INDEX CONCURRENTLY idx_orders_total_cents ON orders (total_cents);\n";
    let safe_files = vec![(
        "002_add_total_idx.sql".to_string(),
        safe_mig_sql.to_string(),
    )];
    let sql_lint_ok = lint_sql_migrations(&safe_files);
    assert!(sql_lint_ok.passed);

    let live_mig_ok = prove_sqlite_migrations_under_replay(
        &cand_db,
        &safe_files,
        &[
            "SELECT id, total_cents FROM orders WHERE customer_email = 'test@masked.invalid'"
                .to_string(),
        ],
        250,
        4,
    )
    .await
    .unwrap();
    assert!(live_mig_ok.db_lock_proof.passed);
    assert!(live_mig_ok.plan_regressions.is_empty());
    assert!(live_mig_ok.integrity_ok);
    assert!(live_mig_ok.reader_queries_executed >= 4);

    // 5. Boot S1 (AwsEmulator + TelemetryGateway) + Live SQLite-backed Tri-Fork servers!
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
                    .uri("/configs")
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
                    .uri("/configs/tax.json")
                    .header("host", aws_handle.local_addr().to_string())
                    .header("content-type", "application/json")
                    .body(Full::new(Bytes::from_static(br#"{"vat_bps":2000}"#)))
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

    let (ba_addr, stop_ba) = spawn_sqlite_backed_checkout_server(
        fork_root.join("s3-base-a/ledger.db"),
        aws_handle.local_addr(),
        gw_handle.local_addr(),
        "base_a",
    )
    .await;
    let (bb_addr, stop_bb) = spawn_sqlite_backed_checkout_server(
        fork_root.join("s3-base-b/ledger.db"),
        aws_handle.local_addr(),
        gw_handle.local_addr(),
        "base_b",
    )
    .await;
    let (cand_addr, stop_cand) = spawn_sqlite_backed_checkout_server(
        cand_db.clone(),
        aws_handle.local_addr(),
        gw_handle.local_addr(),
        "cand",
    )
    .await;

    let corpus = ReplayCorpus {
        corpus_id: "ledger-prod-s3".to_string(),
        created_at_utc: "2026-11-28T04:15:00Z".to_string(),
        pii_scrubbed: true,
        exchanges: vec![RecordedExchange {
            exchange_id: "ex-ledger-1".to_string(),
            recorded_at_utc: "2026-11-28T04:15:00Z".to_string(),
            inbound_request: HttpMessage {
                method: Some("GET".to_string()),
                path: Some("/api/summary".to_string()),
                ..Default::default()
            },
            recorded_response: HttpMessage {
                status: Some(200),
                ..Default::default()
            },
            outbound_calls: Vec::new(),
            sql_query_count: Some(2),
        }],
    };

    let tri_report = run_trifork_proof_live(
        &corpus,
        &format!("http://{ba_addr}"),
        &format!("http://{bb_addr}"),
        &format!("http://{cand_addr}"),
        &engine.config().replay,
        Some(live_mig_ok.db_lock_proof.clone()),
    )
    .await
    .unwrap();
    assert!(tri_report.passed);
    assert_eq!(tri_report.breaking_deltas, 0);
    assert!(tri_report
        .auto_masked_noise_paths
        .contains(&"$.trace_nonce".to_string()));

    // 6. Feed live Tri-Fork + Live DB Lock Proof into S2 (AI Council + GitHub + Slack + Signed Changelog)!
    let gh_state = Arc::new(Mutex::new(MiniGhState::default()));
    let (gh_addr, stop_gh) = spawn_mini_github(Arc::clone(&gh_state)).await;
    let gh = GitHubRestAdapter::new(format!("http://{gh_addr}"), "ghs_tok", "mf-s3").unwrap();

    // Record Slack approval for PR #77
    let slack_cb = json!({
        "type": "block_actions",
        "user": { "username": "dba-lead" },
        "actions": [{
            "action_id": "approve_pr",
            "action_ts": "1764291000.1",
            "value": json!({ "repo": "acme/ledger", "pr_number": 77, "commit_sha": "sha77" }).to_string()
        }]
    })
    .to_string();
    let ts = chrono::Utc::now().timestamp().to_string();
    let _sig = compute_slack_signature(b"sec", &ts, slack_cb.as_bytes());
    let slack_dec = parse_slack_interaction_payload(slack_cb.as_bytes()).unwrap();
    engine
        .store()
        .record_pr_approval(&PrApprovalRecord::from_slack_decision(&slack_dec))
        .unwrap();

    let bundle = ProofBundleInput {
        repo: "acme/ledger".to_string(),
        pr_number: Some(77),
        base_commit: "base77".to_string(),
        candidate_commit: "sha77".to_string(),
        change_category: Some("migration".to_string()),
        environment: Some("production".to_string()),
        triggering_actor: "dev-author".to_string(),
        approving_actor: None,
        tri_fork: Some(tri_report),
        browser: None,
        iac: None,
        sql_lint: Some(sql_lint_ok),
        external_signals: Vec::new(),
    };

    let (dec, rcpt, council, chg, comment_md) = engine
        .prove_evaluate_with_council(
            bundle.clone(),
            None,
            "Add concurrent index idx_orders_total_cents",
            "Eliminate full scan on total_cents filter",
        )
        .unwrap();
    assert!(council.passed);
    assert_eq!(dec.action, GateAction::AutoMergeAllowed);
    assert!(comment_md.starts_with(PROOF_COMMENT_MARKER));
    assert!(comment_md.contains("pg_locks"));
    assert!(engine
        .receipt_verify(&rcpt, &engine.public_key_hex())
        .unwrap());
    assert!(engine
        .changelog_verify(&chg, &engine.public_key_hex())
        .unwrap());

    let upsert = gh
        .upsert_pr_proof_comment("acme/ledger", 77, &comment_md)
        .await
        .unwrap();
    assert!(upsert.created);
    assert!(gh
        .merge_pull_request_if_allowed("acme/ledger", 77, "Add index #77", &dec)
        .await
        .unwrap());
    assert_eq!(gh_state.lock().unwrap().merged, vec![77]);

    // Verify OTLP spans from the SQLite-backed servers landed in TelemetryStore (S1)!
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    let slo = engine
        .telemetry_store()
        .service_slo_summary("ledger-api", 100)
        .unwrap();
    assert!(slo.total_spans >= 1);

    gw_handle.shutdown().await;
    aws_handle.shutdown().await;
    let _ = stop_ba.send(());
    let _ = stop_bb.send(());
    let _ = stop_cand.send(());
    let _ = stop_gh.send(());
}
