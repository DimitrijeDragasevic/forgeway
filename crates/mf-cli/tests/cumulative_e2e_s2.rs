//! Cumulative E2E Integration Test #2 (`S1` + `S2` + Core Foundation):
//! Proves that Subsystem 1 (`mf-telemetry`: OTLP gateway, Alarms, AWS emulator) and
//! Subsystem 2 (`mf-forge-mcp` + `mf-gate`: Live GitHub v3 & GitLab v4 REST adapters,
//! 3-Role AI Review Council, Signed Change Log, and Slack Block Kit + `v0` HMAC interactive
//! human approvals) behave seamlessly together end-to-end!

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fs;
use std::net::SocketAddr;
use std::process::Command;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_cli::MakefastEngine;
use mf_forge_mcp::{
    build_slack_alarm_blocks, build_slack_pr_approval_blocks, compute_slack_signature,
    parse_slack_interaction_payload, post_slack_webhook, ForgeAdapter, GitHubRestAdapter,
    GitLabRestAdapter, PrApprovalRecord, PROOF_COMMENT_MARKER,
};
use mf_incident::{reproduce_and_prove_incident, IncidentReproRequest};
use mf_protocol::{
    GateAction, GoldenSnapshotEntry, HttpMessage, IncidentReproStatus, ProofBundleInput,
    RecordedExchange, ReplayCorpus, RiskLevel, TriForkProofReport,
};
use mf_telemetry::{
    alarm_to_incident_alert, generate_service_observability, AlarmEngine, AwsEmulatorServer,
    SpanRecord, TelemetryGatewayServer,
};
use serde_json::{json, Value};
use tokio::net::TcpListener;

#[derive(Default)]
struct MockForgeAndSlackState {
    gh_comments: Vec<(u64, String)>,
    gh_comment_posts: usize,
    gh_comment_patches: usize,
    gh_check_runs: Vec<Value>,
    gh_merged_prs: Vec<u64>,
    gl_notes: Vec<(u64, String)>,
    gl_statuses: Vec<Value>,
    gl_merged_mrs: Vec<u64>,
    slack_messages: Vec<Value>,
}

async fn spawn_mock_forge_and_slack_server(
    state: Arc<Mutex<MockForgeAndSlackState>>,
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
                                let (status, resp_json) = match (method, path.as_str()) {
                                    // --- GitHub REST v3 ---
                                    (Method::GET, "/repos/acme/orders/issues/55/comments") => {
                                        let arr: Vec<Value> = guard
                                            .gh_comments
                                            .iter()
                                            .map(|(id, body)| json!({ "id": id, "body": body, "html_url": format!("http://gh.local/c/{id}") }))
                                            .collect();
                                        (200u16, Value::Array(arr))
                                    }
                                    (Method::POST, "/repos/acme/orders/issues/55/comments") => {
                                        let v: Value = serde_json::from_slice(&body_bytes).unwrap();
                                        let id = 500 + guard.gh_comments.len() as u64 + 1;
                                        let body_str = v["body"].as_str().unwrap_or_default().to_string();
                                        guard.gh_comments.push((id, body_str));
                                        guard.gh_comment_posts += 1;
                                        (201u16, json!({ "id": id, "body": v["body"], "html_url": format!("http://gh.local/c/{id}") }))
                                    }
                                    (Method::PATCH, p) if p.starts_with("/repos/acme/orders/issues/comments/") => {
                                        let id: u64 = p.rsplit('/').next().unwrap().parse().unwrap();
                                        let v: Value = serde_json::from_slice(&body_bytes).unwrap();
                                        let body_str = v["body"].as_str().unwrap_or_default().to_string();
                                        for item in &mut guard.gh_comments {
                                            if item.0 == id {
                                                item.1 = body_str.clone();
                                            }
                                        }
                                        guard.gh_comment_patches += 1;
                                        (200u16, json!({ "id": id, "body": body_str, "html_url": format!("http://gh.local/c/{id}") }))
                                    }
                                    (Method::POST, "/repos/acme/orders/check-runs") => {
                                        let v: Value = serde_json::from_slice(&body_bytes).unwrap();
                                        guard.gh_check_runs.push(v);
                                        let id = 900 + guard.gh_check_runs.len() as u64;
                                        (201u16, json!({ "id": id }))
                                    }
                                    (Method::PUT, "/repos/acme/orders/pulls/55/merge") => {
                                        guard.gh_merged_prs.push(55);
                                        (200u16, json!({ "merged": true, "sha": "merged55" }))
                                    }
                                    // --- GitLab REST v4 ---
                                    (Method::GET, "/api/v4/projects/acme%2Forders/merge_requests/55/notes") => {
                                        let arr: Vec<Value> = guard
                                            .gl_notes
                                            .iter()
                                            .map(|(id, body)| json!({ "id": id, "body": body }))
                                            .collect();
                                        (200u16, Value::Array(arr))
                                    }
                                    (Method::POST, "/api/v4/projects/acme%2Forders/merge_requests/55/notes") => {
                                        let v: Value = serde_json::from_slice(&body_bytes).unwrap();
                                        let id = 700 + guard.gl_notes.len() as u64 + 1;
                                        guard.gl_notes.push((id, v["body"].as_str().unwrap_or_default().to_string()));
                                        (201u16, json!({ "id": id, "body": v["body"] }))
                                    }
                                    (Method::PUT, p) if p.starts_with("/api/v4/projects/acme%2Forders/merge_requests/55/notes/") => {
                                        let id: u64 = p.rsplit('/').next().unwrap().parse().unwrap();
                                        let v: Value = serde_json::from_slice(&body_bytes).unwrap();
                                        let body_str = v["body"].as_str().unwrap_or_default().to_string();
                                        for item in &mut guard.gl_notes {
                                            if item.0 == id {
                                                item.1 = body_str.clone();
                                            }
                                        }
                                        (200u16, json!({ "id": id, "body": body_str }))
                                    }
                                    (Method::POST, p) if p.starts_with("/api/v4/projects/acme%2Forders/statuses/") => {
                                        let v: Value = serde_json::from_slice(&body_bytes).unwrap();
                                        guard.gl_statuses.push(v);
                                        (201u16, json!({ "id": 801 }))
                                    }
                                    (Method::PUT, "/api/v4/projects/acme%2Forders/merge_requests/55/merge") => {
                                        guard.gl_merged_mrs.push(55);
                                        (200u16, json!({ "state": "merged" }))
                                    }
                                    // --- Slack Webhook ---
                                    (Method::POST, "/slack/webhook") => {
                                        let v: Value = serde_json::from_slice(&body_bytes).unwrap();
                                        guard.slack_messages.push(v);
                                        (200u16, json!({ "ok": true }))
                                    }
                                    _ => (404u16, json!({ "error": path })),
                                };

                                Ok::<_, Infallible>(
                                    Response::builder()
                                        .status(StatusCode::from_u16(status).unwrap())
                                        .header("content-type", "application/json")
                                        .body(Full::new(Bytes::from(resp_json.to_string())))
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

async fn spawn_order_service(healthy: bool) -> (SocketAddr, tokio::sync::oneshot::Sender<()>) {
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
                        let svc = service_fn(move |_req: Request<hyper::body::Incoming>| async move {
                            let (status, body) = if healthy {
                                (200u16, r#"{"order_status":"confirmed"}"#)
                            } else {
                                (500u16, r#"{"error":"inventory_deadlock"}"#)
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

#[tokio::test]
async fn cumulative_s1_s2_telemetry_alarm_to_slack_ai_council_github_gitlab_and_signed_changelog() {
    let temp = tempfile::tempdir().unwrap();
    let repo_root = temp.path().join("orders-platform");
    fs::create_dir_all(&repo_root).unwrap();
    let bin = env!("CARGO_BIN_EXE_makefast");

    // 1. Initialize workspace in `ask` mode
    let init_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "init",
            "--name",
            "orders-platform",
            "--mode",
            "ask",
        ])
        .output()
        .unwrap();
    assert!(init_out.status.success());

    let engine = Arc::new(MakefastEngine::open_or_default(&repo_root).unwrap());

    // 2. Boot S1 (AwsEmulator + TelemetryGateway + AlarmEngine) & S2 (Mock GitHub + GitLab + Slack API)
    let aws_emu = Arc::new(AwsEmulatorServer::new());
    let aws_handle = aws_emu
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();

    let obs = generate_service_observability(engine.config(), &[], 0.99, 250.0);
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

    let mock_state = Arc::new(Mutex::new(MockForgeAndSlackState::default()));
    let (forge_addr, stop_forge) = spawn_mock_forge_and_slack_server(Arc::clone(&mock_state)).await;
    let forge_base = format!("http://{forge_addr}");
    let slack_webhook_url = format!("http://{forge_addr}/slack/webhook");

    // 3. Ingest OTLP 500 error spans -> AlarmEngine fires -> post Slack Block Kit alarm notification!
    let spans: Vec<SpanRecord> = (0..8)
        .map(|i| SpanRecord {
            trace_id: format!("tr-{i}"),
            span_id: format!("sp-{i}"),
            service_name: "orders-platform".to_string(),
            operation_name: "POST /api/orders".to_string(),
            http_route: Some("/api/orders".to_string()),
            status_code: if i < 3 { 500 } else { 200 },
            duration_ms: 45.0,
            is_error: i < 3,
            attributes: BTreeMap::new(),
            recorded_at_utc: "2026-11-28T04:00:00Z".to_string(),
        })
        .collect();
    engine.telemetry_store().insert_spans(&spans).unwrap();
    let active_alarms = alarm_engine
        .evaluate_service_rules(engine.telemetry_store(), &obs.alert_rules)
        .unwrap();
    assert_eq!(active_alarms.len(), 1);

    let alarm_blocks = build_slack_alarm_blocks(
        &active_alarms[0].service,
        &active_alarms[0].title,
        active_alarms[0].error_rate * 100.0,
        &active_alarms[0].alarm_id,
        "http://127.0.0.1:8789",
    );
    post_slack_webhook(&slack_webhook_url, &alarm_blocks)
        .await
        .unwrap();
    assert_eq!(mock_state.lock().unwrap().slack_messages.len(), 1);

    // 4. Reproduce crash on pre-incident CoW fork via mf-incident
    let snap_dir = temp.path().join("snap-orders");
    fs::create_dir_all(&snap_dir).unwrap();
    fs::write(snap_dir.join("seed.sql"), "SELECT 1;\n").unwrap();
    engine
        .incident_store()
        .register_snapshot(&GoldenSnapshotEntry {
            snapshot_id: "snap-orders-01".to_string(),
            created_at_utc: "2020-01-01T00:00:00Z".to_string(),
            path: snap_dir.to_string_lossy().into_owned(),
            commit_sha: "base55".to_string(),
        })
        .unwrap();

    let (broken_addr, stop_broken) = spawn_order_service(false).await;
    let (fixed_addr, stop_fixed) = spawn_order_service(true).await;

    let corpus = ReplayCorpus {
        corpus_id: "orders-burst".to_string(),
        created_at_utc: "2026-11-28T04:00:05Z".to_string(),
        pii_scrubbed: true,
        exchanges: vec![RecordedExchange {
            exchange_id: "ex-ord-1".to_string(),
            recorded_at_utc: "2026-11-28T04:00:01Z".to_string(),
            inbound_request: HttpMessage {
                method: Some("POST".to_string()),
                path: Some("/api/orders".to_string()),
                ..Default::default()
            },
            recorded_response: HttpMessage {
                status: Some(500),
                ..Default::default()
            },
            outbound_calls: Vec::new(),
            sql_query_count: Some(1),
        }],
    };
    let (inc_rep, _) = reproduce_and_prove_incident(
        engine.fork_manager(),
        engine.incident_store(),
        engine.signer(),
        engine.config(),
        IncidentReproRequest {
            alert: alarm_to_incident_alert(&active_alarms[0]),
            corpus,
            broken_origin: format!("http://{broken_addr}"),
            candidate_fix_origin: Some(format!("http://{fixed_addr}")),
            candidate_fix_commit: Some("cand55sha".to_string()),
            repo: "acme/orders".to_string(),
            fork_target_root: engine.state_dir().join("forks"),
            mask_salt: "s2-salt".to_string(),
            safety_margin_secs: 60,
        },
    )
    .await
    .unwrap();
    assert_eq!(inc_rep.status, IncidentReproStatus::FixProven);

    // 5. Evaluate PR #55 BEFORE human approval: AI Council passes, Gate returns `AwaitHumanApproval`
    let gh = GitHubRestAdapter::new(&forge_base, "ghs_test_token", "makefast-e2e").unwrap();
    let gl = GitLabRestAdapter::new(&forge_base, "glpat_test_token").unwrap();

    let bundle_unapproved = ProofBundleInput {
        repo: "acme/orders".to_string(),
        pr_number: Some(55),
        base_commit: "base55".to_string(),
        candidate_commit: "cand55sha".to_string(),
        change_category: Some("bugfix".to_string()),
        environment: Some("production".to_string()),
        triggering_actor: "makefast-agent".to_string(),
        approving_actor: None,
        tri_fork: Some(TriForkProofReport {
            total_exchanges: 2,
            identical_count: 2,
            auto_masked_noise_paths: Vec::new(),
            deltas: Vec::new(),
            breaking_deltas: 0,
            base_5xx_count: 0,
            candidate_5xx_count: 0,
            base_sql_queries: 3,
            candidate_sql_queries: 3,
            db_lock_proof: None,
            passed: true,
        }),
        browser: None,
        iac: None,
        sql_lint: None,
        external_signals: vec![mf_protocol::ExternalCheckSignal {
            source: "unit-tests".to_string(),
            passed: true,
            raised_risk: None,
            summary: "inventory lock ordering tests passed".to_string(),
        }],
    };
    let clean_diff = "--- a/src/orders.rs\n+++ b/src/orders.rs\n@@ -10,1 +10,2 @@\n+let lock = acquire_ordered();\n";
    let (dec1, _rcpt1, council1, chg1, comment1) = engine
        .prove_evaluate_with_council(
            bundle_unapproved.clone(),
            Some(clean_diff),
            "Fix inventory lock ordering on POST /api/orders",
            "Triggered by active alarm on orders-platform",
        )
        .unwrap();

    assert!(council1.passed);
    assert_eq!(dec1.action, GateAction::AwaitHumanApproval);
    assert!(comment1.starts_with(PROOF_COMMENT_MARKER));
    assert!(comment1.contains("AI Review Council"));
    assert!(engine
        .changelog_verify(&chg1, &engine.public_key_hex())
        .unwrap());

    // Publish initial comment + check-run to GitHub & GitLab; verify merge is NOT allowed yet!
    let gh_c1 = gh
        .upsert_pr_proof_comment("acme/orders", 55, &comment1)
        .await
        .unwrap();
    assert!(gh_c1.created);
    let _ = gh
        .publish_check_run("acme/orders", &bundle_unapproved, &dec1, &comment1)
        .await
        .unwrap();
    assert!(
        !ForgeAdapter::merge_pull_request_if_allowed(&gh, "acme/orders", 55, "Fix #55", &dec1)
            .await
            .unwrap()
    );

    let gl_c1 = gl
        .upsert_pr_proof_comment("acme/orders", 55, &comment1)
        .await
        .unwrap();
    assert!(gl_c1.created);

    // Send interactive PR approval Block Kit message to Slack!
    let pr_blocks = build_slack_pr_approval_blocks(
        "acme/orders",
        55,
        "cand55sha",
        RiskLevel::Low,
        "Fix proven (5xx: 1 -> 0)",
        "https://github.com/acme/orders/pull/55",
    );
    post_slack_webhook(&slack_webhook_url, &pr_blocks)
        .await
        .unwrap();
    assert_eq!(mock_state.lock().unwrap().slack_messages.len(), 2);

    // 6. Simulate human reviewer `@sara-sec` clicking "Approve Change" in Slack (`X-Slack-Signature` verified via CLI!)
    let slack_secret = "slack_signing_secret_s2";
    let slack_callback_json = json!({
        "type": "block_actions",
        "user": { "username": "sara-sec" },
        "actions": [{
            "action_id": "approve_pr",
            "action_ts": "1764290000.123",
            "value": json!({
                "repo": "acme/orders",
                "pr_number": 55,
                "commit_sha": "cand55sha"
            }).to_string()
        }]
    })
    .to_string();
    let ts_str = chrono::Utc::now().timestamp().to_string();
    let slack_sig = compute_slack_signature(
        slack_secret.as_bytes(),
        &ts_str,
        slack_callback_json.as_bytes(),
    );
    let parsed_slack = parse_slack_interaction_payload(slack_callback_json.as_bytes()).unwrap();
    assert!(parsed_slack.approved);
    assert_eq!(parsed_slack.actor_handle, "sara-sec");

    // Verify CLI `slack-approve` command verifies HMAC and persists approval in `StateStore`!
    let cb_path = temp.path().join("slack_cb.json");
    fs::write(&cb_path, &slack_callback_json).unwrap();
    let slack_cli_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "slack-approve",
            cb_path.to_str().unwrap(),
            "--secret",
            slack_secret,
            "--timestamp",
            &ts_str,
            "--signature",
            &slack_sig,
        ])
        .output()
        .unwrap();
    assert!(
        slack_cli_out.status.success(),
        "slack-approve failed: {}",
        String::from_utf8_lossy(&slack_cli_out.stderr)
    );
    let _ = PrApprovalRecord::from_slack_decision(&parsed_slack);

    // 7. Re-evaluate PR #55: Engine auto-loads `@sara-sec` Slack approval -> `AutoMergeAllowed`!
    //    GitHub (`PATCH`) and GitLab (`PUT`) update the SINGLE existing comment IN PLACE and squash-merge!
    let (dec2, _rcpt2, _council2, chg2, comment2) = engine
        .prove_evaluate_with_council(
            bundle_unapproved.clone(),
            Some(clean_diff),
            "Fix inventory lock ordering on POST /api/orders",
            "Approved via Slack by @sara-sec",
        )
        .unwrap();
    assert_eq!(dec2.action, GateAction::AutoMergeAllowed);
    assert_eq!(chg2.approved_by, "sara-sec");
    assert_eq!(chg2.approval_source, "slack");

    let gh_c2 = gh
        .upsert_pr_proof_comment("acme/orders", 55, &comment2)
        .await
        .unwrap();
    assert!(gh_c2.updated());
    assert_eq!(gh_c2.comment_id, gh_c1.comment_id);
    assert!(gh
        .merge_pull_request_if_allowed("acme/orders", 55, "Fix #55", &dec2)
        .await
        .unwrap());

    let gl_c2 = gl
        .upsert_pr_proof_comment("acme/orders", 55, &comment2)
        .await
        .unwrap();
    assert!(gl_c2.updated());
    assert_eq!(gl_c2.comment_id, gl_c1.comment_id);
    let _ = gl
        .publish_check_run("acme/orders", &bundle_unapproved, &dec2, &comment2)
        .await
        .unwrap();
    assert!(gl
        .merge_pull_request_if_allowed("acme/orders", 55, "Fix !55", &dec2)
        .await
        .unwrap());

    {
        let guard = mock_state.lock().unwrap();
        assert_eq!(
            guard.gh_comments.len(),
            1,
            "must keep exactly 1 PR comment!"
        );
        assert_eq!(guard.gh_comment_posts, 1);
        assert_eq!(guard.gh_comment_patches, 1);
        assert_eq!(guard.gh_merged_prs, vec![55]);
        assert_eq!(guard.gl_notes.len(), 1, "must keep exactly 1 GitLab note!");
        assert_eq!(guard.gl_merged_mrs, vec![55]);
    }

    // Verify `makefast changelog list --json` CLI lists both signed entries!
    let chg_list_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--json",
            "changelog",
            "list",
        ])
        .output()
        .unwrap();
    assert!(chg_list_out.status.success());
    let entries_json: Vec<Value> = serde_json::from_slice(&chg_list_out.stdout).unwrap();
    assert_eq!(entries_json.len(), 2);

    gw_handle.shutdown().await;
    aws_handle.shutdown().await;
    let _ = stop_forge.send(());
    let _ = stop_broken.send(());
    let _ = stop_fixed.send(());
}
