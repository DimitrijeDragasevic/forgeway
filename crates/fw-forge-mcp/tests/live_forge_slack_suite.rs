//! End-to-end integration tests for Subsystem 2 in `fw-forge-mcp`:
//! - Live Hyper HTTP/1.1 mock GitHub REST v3 API (`GitHubRestAdapter`)
//! - Live Hyper HTTP/1.1 mock GitLab REST v4 API (`GitLabRestAdapter` + `dyn ForgeAdapter`)
//! - `render_pr_proof_comment_with_council` + 100% backwards-compatible `render_pr_proof_comment`
//! - Slack `v0` HMAC-SHA256 verification (valid, tampered, replay-skew rejected), Block Kit
//!   builders, live webhook delivery, URL-encoded `payload=...` interactive callback parsing
//! - SQLite `StateStore` `changelog_entries` & `pr_approvals` persistence and gate integration.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use fw_forge_mcp::{
    build_slack_alarm_blocks, build_slack_pr_approval_blocks, compute_slack_signature,
    parse_slack_interaction_payload, post_slack_webhook, render_pr_proof_comment,
    render_pr_proof_comment_with_council, verify_slack_signature, ForgeAdapter, ForgeKind,
    GitHubRestAdapter, GitLabRestAdapter, PrApprovalRecord, StateStore, PROOF_COMMENT_MARKER,
};
use fw_gate::{
    evaluate_ai_council, evaluate_gate, sign_changelog_entry, sign_receipt, verify_changelog_entry,
    AiReviewInput, ChangeLogRecordInput, ReceiptSigner,
};
use fw_protocol::{
    ApprovalMode, ForgewayConfig, GateAction, GateDecision, ProofBundleInput, RiskLevel,
    TriForkProofReport,
};
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

struct MockHttpServer {
    addr: SocketAddr,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl MockHttpServer {
    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

impl Drop for MockHttpServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

async fn spawn_mock_server<F>(handler: F) -> MockHttpServer
where
    F: Fn(Method, String, Vec<(String, String)>, Bytes) -> (StatusCode, Value)
        + Send
        + Sync
        + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local_addr");
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { continue; };
                    let io = TokioIo::new(stream);
                    let handler = Arc::clone(&handler);
                    tokio::spawn(async move {
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let handler = Arc::clone(&handler);
                            async move {
                                let method = req.method().clone();
                                let pq = req
                                    .uri()
                                    .path_and_query()
                                    .map(|p| p.as_str().to_string())
                                    .unwrap_or_else(|| req.uri().path().to_string());
                                let headers: Vec<(String, String)> = req
                                    .headers()
                                    .iter()
                                    .map(|(k, v)| {
                                        (
                                            k.as_str().to_ascii_lowercase(),
                                            v.to_str().unwrap_or("").to_string(),
                                        )
                                    })
                                    .collect();
                                let body = req
                                    .into_body()
                                    .collect()
                                    .await
                                    .map(|c| c.to_bytes())
                                    .unwrap_or_default();
                                let (status, resp_json) = handler(method, pq, headers, body);
                                let resp = Response::builder()
                                    .status(status)
                                    .header(header::CONTENT_TYPE, "application/json")
                                    .body(Full::new(Bytes::from(resp_json.to_string())))
                                    .unwrap();
                                Ok::<_, Infallible>(resp)
                            }
                        });
                        let _ = http1::Builder::new().serve_connection(io, svc).await;
                    });
                }
            }
        }
    });

    MockHttpServer {
        addr,
        shutdown_tx: Some(shutdown_tx),
    }
}

fn percent_encode_form_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() * 2);
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.') {
            out.push(char::from(b));
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn sample_bundle(pr_number: u64, commit_sha: &str) -> ProofBundleInput {
    ProofBundleInput {
        repo: "acme/checkout".to_string(),
        pr_number: Some(pr_number),
        base_commit: "base0001".to_string(),
        candidate_commit: commit_sha.to_string(),
        change_category: Some("backend".to_string()),
        environment: Some("production".to_string()),
        triggering_actor: "forgeway-bot".to_string(),
        approving_actor: None,
        tri_fork: Some(TriForkProofReport {
            total_exchanges: 50,
            identical_count: 50,
            auto_masked_noise_paths: vec!["$.request_id".to_string()],
            deltas: Vec::new(),
            breaking_deltas: 0,
            base_5xx_count: 0,
            candidate_5xx_count: 0,
            base_sql_queries: 100,
            candidate_sql_queries: 100,
            db_lock_proof: None,
            passed: true,
        }),
        browser: None,
        iac: None,
        sql_lint: None,
        external_signals: Vec::new(),
    }
}

#[derive(Default)]
struct GitHubMockState {
    comments: Vec<(u64, String)>,
    post_comment_calls: usize,
    patch_comment_calls: usize,
    check_runs: Vec<Value>,
    opened_prs: Vec<Value>,
    merge_calls: Vec<Value>,
}

#[tokio::test]
async fn live_github_rest_adapter_single_comment_upsert_checks_prs_and_merge_gate() {
    let state = Arc::new(Mutex::new(GitHubMockState {
        comments: vec![(100, "Initial human reviewer question".to_string())],
        ..Default::default()
    }));

    let state_srv = Arc::clone(&state);
    let server = spawn_mock_server(move |method, pq, headers, body| {
        let auth = headers
            .iter()
            .find(|(k, _)| k == "authorization")
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        if auth != "Bearer ghp_live_test_token_123" {
            return (StatusCode::UNAUTHORIZED, json!({"message": "bad token"}));
        }
        let ua = headers
            .iter()
            .find(|(k, _)| k == "user-agent")
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        assert_eq!(ua, "forgeway-e2e/1.0");

        let mut st = state_srv.lock().unwrap();
        match (method.as_str(), pq.as_str()) {
            ("POST", "/repos/acme/checkout/pulls") => {
                let payload: Value = serde_json::from_slice(&body).unwrap();
                st.opened_prs.push(payload);
                (
                    StatusCode::CREATED,
                    json!({
                        "number": 42,
                        "html_url": "https://github.example/acme/checkout/pull/42",
                        "head": { "sha": "cand0001" }
                    }),
                )
            }
            ("GET", "/repos/acme/checkout/issues/42/comments") => {
                let list: Vec<Value> = st
                    .comments
                    .iter()
                    .map(|(id, b)| {
                        json!({
                            "id": id,
                            "body": b,
                            "html_url": format!("https://github.example/acme/checkout/pull/42#issuecomment-{id}")
                        })
                    })
                    .collect();
                (StatusCode::OK, Value::Array(list))
            }
            ("POST", "/repos/acme/checkout/issues/42/comments") => {
                let payload: Value = serde_json::from_slice(&body).unwrap();
                let body_str = payload["body"].as_str().unwrap().to_string();
                let new_id = 201_u64;
                st.post_comment_calls += 1;
                st.comments.push((new_id, body_str.clone()));
                (
                    StatusCode::CREATED,
                    json!({
                        "id": new_id,
                        "body": body_str,
                        "html_url": "https://github.example/acme/checkout/pull/42#issuecomment-201"
                    }),
                )
            }
            ("PATCH", "/repos/acme/checkout/issues/comments/201") => {
                let payload: Value = serde_json::from_slice(&body).unwrap();
                let body_str = payload["body"].as_str().unwrap().to_string();
                st.patch_comment_calls += 1;
                for (id, existing_body) in &mut st.comments {
                    if *id == 201 {
                        *existing_body = body_str.clone();
                    }
                }
                (
                    StatusCode::OK,
                    json!({
                        "id": 201,
                        "body": body_str,
                        "html_url": "https://github.example/acme/checkout/pull/42#issuecomment-201"
                    }),
                )
            }
            ("POST", "/repos/acme/checkout/check-runs") => {
                let payload: Value = serde_json::from_slice(&body).unwrap();
                st.check_runs.push(payload);
                let id = 7000 + st.check_runs.len() as u64;
                (StatusCode::CREATED, json!({ "id": id }))
            }
            ("PUT", "/repos/acme/checkout/pulls/42/merge") => {
                let payload: Value = serde_json::from_slice(&body).unwrap();
                st.merge_calls.push(payload);
                (
                    StatusCode::OK,
                    json!({ "merged": true, "sha": "merged_squash_sha" }),
                )
            }
            _ => (
                StatusCode::NOT_FOUND,
                json!({ "error": format!("unexpected route {} {}", method, pq) }),
            ),
        }
    })
    .await;

    let gh = GitHubRestAdapter::new(
        server.base_url(),
        "ghp_live_test_token_123",
        "forgeway-e2e/1.0",
    )
    .expect("construct GitHubRestAdapter");
    assert_eq!(gh.forge_kind(), ForgeKind::GitHub);
    assert!(format!("{gh:?}").contains("[REDACTED]"));

    // 1. Open PR
    let opened = gh
        .open_pull_request(
            "acme/checkout",
            "fw/fix-latency",
            "main",
            "fix(checkout): optimize query plan",
            "Automated Forgeway proof PR",
        )
        .await
        .expect("open PR");
    assert_eq!(opened.number, 42);
    assert_eq!(opened.head_sha.as_deref(), Some("cand0001"));

    // 2. First push -> creates comment #201 via POST, embedding AI Review Council section
    let cfg = ForgewayConfig::from_toml_str(
        "[project]\nname = \"checkout\"\n[approval]\nmode = \"ask\"\n",
    )
    .unwrap();
    let bundle_v1 = sample_bundle(42, "cand0001");
    let decision_v1 = evaluate_gate(&cfg, &bundle_v1);
    assert_eq!(decision_v1.action, GateAction::AwaitHumanApproval);

    let council_v1 = evaluate_ai_council(&AiReviewInput::new(&bundle_v1));
    assert!(council_v1.passed);

    // Verify 100% backwards compatibility when council == None
    let legacy_md = render_pr_proof_comment(&bundle_v1, &decision_v1, None);
    let none_council_md =
        render_pr_proof_comment_with_council(&bundle_v1, &decision_v1, None, None);
    assert_eq!(legacy_md, none_council_md);

    let body_v1 =
        render_pr_proof_comment_with_council(&bundle_v1, &decision_v1, None, Some(&council_v1));
    assert!(body_v1.starts_with(PROOF_COMMENT_MARKER));
    assert!(body_v1.contains("### AI Review Council"));

    let upsert_1 = gh
        .upsert_pr_proof_comment("acme/checkout", 42, &body_v1)
        .await
        .expect("first upsert creates comment");
    assert!(upsert_1.created);
    assert_eq!(upsert_1.comment_id, 201);

    let check_id = gh
        .publish_check_run("acme/checkout", &bundle_v1, &decision_v1, &body_v1)
        .await
        .expect("publish check run");
    assert_eq!(check_id, 7001);

    // 3. Refuses merge while AwaitHumanApproval (zero HTTP PUT calls!)
    let merged_while_waiting = gh
        .merge_pull_request_if_allowed(
            "acme/checkout",
            42,
            "fix(checkout): optimize query plan (#42)",
            &decision_v1,
        )
        .await
        .expect("merge check succeeds cleanly with false");
    assert!(!merged_while_waiting);
    assert_eq!(state.lock().unwrap().merge_calls.len(), 0);

    // 4. Second push with human approval -> updates SAME comment #201 in place via PATCH and merges!
    let mut bundle_v2 = sample_bundle(42, "cand0002");
    bundle_v2.approving_actor = Some("staff-reviewer".to_string());
    let decision_v2 = evaluate_gate(&cfg, &bundle_v2);
    assert_eq!(decision_v2.action, GateAction::AutoMergeAllowed);

    let signer = ReceiptSigner::generate();
    let receipt_v2 = sign_receipt(&signer, &bundle_v2, decision_v2.clone()).unwrap();
    let body_v2 = render_pr_proof_comment_with_council(
        &bundle_v2,
        &decision_v2,
        Some(&receipt_v2),
        Some(&council_v1),
    );

    let upsert_2 = gh
        .upsert_pr_proof_comment("acme/checkout", 42, &body_v2)
        .await
        .expect("second upsert updates comment in place");
    assert!(!upsert_2.created);
    assert!(upsert_2.updated());
    assert_eq!(upsert_2.comment_id, 201);

    let merged_after_approval = gh
        .merge_pull_request_if_allowed(
            "acme/checkout",
            42,
            "fix(checkout): optimize query plan (#42)",
            &decision_v2,
        )
        .await
        .expect("merge succeeds");
    assert!(merged_after_approval);

    let st = state.lock().unwrap();
    assert_eq!(st.post_comment_calls, 1);
    assert_eq!(st.patch_comment_calls, 1);
    assert_eq!(st.comments.len(), 2); // 1 human + 1 Forgeway comment updated in place!
    assert!(st.comments[1].1.contains("cand0002"));
    assert_eq!(st.merge_calls.len(), 1);
    assert_eq!(st.merge_calls[0]["merge_method"], "squash");
}

#[derive(Default)]
struct GitLabMockState {
    notes: Vec<(u64, String)>,
    post_note_calls: usize,
    put_note_calls: usize,
    statuses: Vec<Value>,
    opened_mrs: Vec<Value>,
    merge_calls: Vec<Value>,
}

#[tokio::test]
async fn live_gitlab_rest_adapter_single_note_upsert_commit_status_mr_and_merge_gate() {
    let state = Arc::new(Mutex::new(GitLabMockState {
        notes: vec![(50, "Existing discussion note".to_string())],
        ..Default::default()
    }));

    let state_srv = Arc::clone(&state);
    let server = spawn_mock_server(move |method, pq, headers, body| {
        let priv_tok = headers
            .iter()
            .find(|(k, _)| k == "private-token")
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        if priv_tok != "glpat-live-token-xyz" {
            return (StatusCode::UNAUTHORIZED, json!({"message": "401 Unauthorized"}));
        }

        let mut st = state_srv.lock().unwrap();
        match (method.as_str(), pq.as_str()) {
            ("POST", "/api/v4/projects/acme%2Fplatform%2Fcheckout/merge_requests") => {
                let payload: Value = serde_json::from_slice(&body).unwrap();
                st.opened_mrs.push(payload);
                (
                    StatusCode::CREATED,
                    json!({
                        "iid": 77,
                        "web_url": "https://gitlab.example/acme/platform/checkout/-/merge_requests/77",
                        "sha": "glsha001"
                    }),
                )
            }
            ("GET", "/api/v4/projects/acme%2Fplatform%2Fcheckout/merge_requests/77/notes") => {
                let notes: Vec<Value> = st
                    .notes
                    .iter()
                    .map(|(id, b)| json!({ "id": id, "body": b }))
                    .collect();
                (StatusCode::OK, Value::Array(notes))
            }
            ("POST", "/api/v4/projects/acme%2Fplatform%2Fcheckout/merge_requests/77/notes") => {
                let payload: Value = serde_json::from_slice(&body).unwrap();
                let b = payload["body"].as_str().unwrap().to_string();
                let note_id = 901_u64;
                st.post_note_calls += 1;
                st.notes.push((note_id, b.clone()));
                (StatusCode::CREATED, json!({ "id": note_id, "body": b }))
            }
            (
                "PUT",
                "/api/v4/projects/acme%2Fplatform%2Fcheckout/merge_requests/77/notes/901",
            ) => {
                let payload: Value = serde_json::from_slice(&body).unwrap();
                let b = payload["body"].as_str().unwrap().to_string();
                st.put_note_calls += 1;
                for (id, existing) in &mut st.notes {
                    if *id == 901 {
                        *existing = b.clone();
                    }
                }
                (StatusCode::OK, json!({ "id": 901, "body": b }))
            }
            ("POST", "/api/v4/projects/acme%2Fplatform%2Fcheckout/statuses/glsha001") => {
                let payload: Value = serde_json::from_slice(&body).unwrap();
                st.statuses.push(payload);
                (StatusCode::CREATED, json!({ "id": 8801, "status": "success" }))
            }
            ("PUT", "/api/v4/projects/acme%2Fplatform%2Fcheckout/merge_requests/77/merge") => {
                let payload: Value = serde_json::from_slice(&body).unwrap();
                st.merge_calls.push(payload);
                (StatusCode::OK, json!({ "iid": 77, "state": "merged" }))
            }
            _ => (
                StatusCode::NOT_FOUND,
                json!({ "error": format!("unexpected GitLab route {} {}", method, pq) }),
            ),
        }
    })
    .await;

    // Exercise through trait object `Arc<dyn ForgeAdapter>` to prove polymorphic forge portability!
    let adapter: Arc<dyn ForgeAdapter> = Arc::new(
        GitLabRestAdapter::new(server.base_url(), "glpat-live-token-xyz").expect("GitLab adapter"),
    );
    assert_eq!(adapter.forge_kind(), ForgeKind::GitLab);

    let mr = adapter
        .open_pull_request(
            "acme/platform/checkout",
            "fw/repro-fix",
            "main",
            "fix: guard null currency",
            "Proven against incident replay",
        )
        .await
        .expect("open GitLab MR");
    assert_eq!(mr.number, 77);

    let mut bundle = sample_bundle(77, "glsha001");
    bundle.repo = "acme/platform/checkout".to_string();

    let wait_decision = GateDecision {
        effective_mode: ApprovalMode::Ask,
        computed_risk: RiskLevel::Medium,
        checks_passed: true,
        distinct_approver_satisfied: false,
        action: GateAction::AwaitHumanApproval,
        reasons: vec!["Awaiting human review".to_string()],
    };
    let body_1 = render_pr_proof_comment(&bundle, &wait_decision, None);

    // First push -> POST .../notes
    let note_1 = adapter
        .upsert_pr_proof_comment("acme/platform/checkout", 77, &body_1)
        .await
        .expect("create MR note");
    assert!(note_1.created);
    assert_eq!(note_1.comment_id, 901);

    // Commit status -> POST .../statuses/glsha001
    let status_id = adapter
        .publish_check_run("acme/platform/checkout", &bundle, &wait_decision, &body_1)
        .await
        .expect("publish GitLab status");
    assert_eq!(status_id, 8801);

    // Refuses merge when AwaitHumanApproval
    assert!(!adapter
        .merge_pull_request_if_allowed(
            "acme/platform/checkout",
            77,
            "fix: guard null currency (!77)",
            &wait_decision
        )
        .await
        .expect("refuse merge"));
    assert_eq!(state.lock().unwrap().merge_calls.len(), 0);

    // Second push -> PUT .../notes/901 (updates single note in place!) + AutoMergeAllowed merge
    let auto_decision = GateDecision {
        effective_mode: ApprovalMode::Auto,
        computed_risk: RiskLevel::Low,
        checks_passed: true,
        distinct_approver_satisfied: true,
        action: GateAction::AutoMergeAllowed,
        reasons: vec!["Approved".to_string()],
    };
    let body_2 = render_pr_proof_comment(&bundle, &auto_decision, None);
    let note_2 = adapter
        .upsert_pr_proof_comment("acme/platform/checkout", 77, &body_2)
        .await
        .expect("update MR note in place");
    assert!(!note_2.created);
    assert_eq!(note_2.comment_id, 901);

    assert!(adapter
        .merge_pull_request_if_allowed(
            "acme/platform/checkout",
            77,
            "fix: guard null currency (!77)",
            &auto_decision
        )
        .await
        .expect("merge MR"));

    let st = state.lock().unwrap();
    assert_eq!(st.post_note_calls, 1);
    assert_eq!(st.put_note_calls, 1);
    assert_eq!(st.notes.len(), 2);
    assert_eq!(st.statuses.len(), 1);
    assert_eq!(st.statuses[0]["state"], "success");
    assert_eq!(st.merge_calls.len(), 1);
    assert_eq!(st.merge_calls[0]["squash"], true);
}

#[tokio::test]
async fn slack_chatops_signature_webhook_urlencoded_approval_and_sqlite_audit_flow() {
    let received_webhooks: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let recv_clone = Arc::clone(&received_webhooks);

    let slack_server = spawn_mock_server(move |method, pq, _headers, body| {
        assert_eq!(method, Method::POST);
        let parsed: Value = serde_json::from_slice(&body).expect("valid slack webhook json");
        recv_clone.lock().unwrap().push((pq, parsed));
        (StatusCode::OK, json!({ "ok": true }))
    })
    .await;

    let webhook_url = format!("{}/services/T001/B002/SLACKHOOK", slack_server.base_url());

    // 1. Build PR approval Block Kit message + incident alarm Block Kit message & post live
    let approval_blocks = build_slack_pr_approval_blocks(
        "acme/checkout",
        42,
        "cand0002",
        RiskLevel::Medium,
        "Tri-Fork 50/50 identical; SQL migration lock 12ms",
        "https://github.example/acme/checkout/pull/42",
    );
    post_slack_webhook(&webhook_url, &approval_blocks)
        .await
        .expect("post PR approval blocks");

    let alarm_blocks = build_slack_alarm_blocks(
        "checkout-api",
        "Elevated 5xx on POST /v1/charge",
        7.35,
        "inc-20261128-01",
        "http://127.0.0.1:4173/incidents/inc-20261128-01",
    );
    post_slack_webhook(&webhook_url, &alarm_blocks)
        .await
        .expect("post alarm blocks");

    {
        let sent = received_webhooks.lock().unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].0, "/services/T001/B002/SLACKHOOK");
        let actions = sent[0].1["blocks"][2]["elements"]
            .as_array()
            .expect("action buttons");
        assert_eq!(actions[0]["action_id"], "approve_pr");
        assert_eq!(actions[1]["action_id"], "reject_pr");
        assert!(sent[1].1["text"].as_str().unwrap().contains("7.35%"));
    }

    // 2. Simulate Slack interactive button click (`application/x-www-form-urlencoded` `payload=...`)
    let approve_button_value = approval_blocks["blocks"][2]["elements"][0]["value"]
        .as_str()
        .expect("button value string");

    let interactive_json = json!({
        "type": "block_actions",
        "user": {
            "id": "U099SRE",
            "username": "sre-oncall",
            "name": "SRE Oncall"
        },
        "container": {
            "type": "message",
            "message_ts": "1732762000.000100"
        },
        "actions": [
            {
                "action_id": "approve_pr",
                "block_id": "forgeway_pr_approval",
                "value": approve_button_value,
                "action_ts": "1732762015.420000"
            }
        ]
    })
    .to_string();

    let form_body = format!("payload={}", percent_encode_form_value(&interactive_json));
    let secret = b"slack-signing-secret-super-strong-2026";
    let ts = "1732762015";
    let valid_sig = compute_slack_signature(secret, ts, form_body.as_bytes());
    assert!(valid_sig.starts_with("v0="));

    // Valid signature within 300s skew -> true
    assert!(verify_slack_signature(
        secret,
        ts,
        &valid_sig,
        form_body.as_bytes(),
        1_732_762_100,
        300
    ));

    // Tampered body -> false
    let mut tampered_body = form_body.clone().into_bytes();
    tampered_body.push(b'X');
    assert!(!verify_slack_signature(
        secret,
        ts,
        &valid_sig,
        &tampered_body,
        1_732_762_100,
        300
    ));

    // Wrong signing secret -> false
    assert!(!verify_slack_signature(
        b"wrong-secret",
        ts,
        &valid_sig,
        form_body.as_bytes(),
        1_732_762_100,
        300
    ));

    // Replay attack: stale timestamp beyond 300s skew (past & future) -> false
    assert!(!verify_slack_signature(
        secret,
        ts,
        &valid_sig,
        form_body.as_bytes(),
        1_732_762_316,
        300
    ));
    assert!(!verify_slack_signature(
        secret,
        ts,
        &valid_sig,
        form_body.as_bytes(),
        1_732_761_700,
        300
    ));

    // 3. Parse URL-encoded Slack callback & persist into SQLite `StateStore`
    let slack_decision =
        parse_slack_interaction_payload(form_body.as_bytes()).expect("parse URL-encoded payload");
    assert_eq!(slack_decision.actor_handle, "sre-oncall");
    assert_eq!(slack_decision.repo, "acme/checkout");
    assert_eq!(slack_decision.pr_number, 42);
    assert_eq!(slack_decision.commit_sha, "cand0002");
    assert!(slack_decision.approved);
    assert_eq!(slack_decision.action_ts, "1732762015.420000");

    // Also verify `reject_pr` direct JSON payload parsing
    let reject_decision = parse_slack_interaction_payload(
        json!({
            "user": { "username": "sec-reviewer" },
            "actions": [{
                "action_id": "reject_pr",
                "value": approve_button_value,
                "action_ts": "1732762099.000001"
            }]
        })
        .to_string()
        .as_bytes(),
    )
    .expect("parse direct JSON reject payload");
    assert!(!reject_decision.approved);
    assert_eq!(reject_decision.actor_handle, "sec-reviewer");

    // 4. Persist PR approval + SignedChangeLogEntry in durable WAL `StateStore`
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("forgeway-s2.db");
    let signer = ReceiptSigner::generate();

    {
        let store = StateStore::open(&db_path).expect("open StateStore");
        let approval_rec = PrApprovalRecord::from_slack_decision(&slack_decision);
        store
            .record_pr_approval(&approval_rec)
            .expect("record_pr_approval");

        let fetched = store
            .get_pr_approval("acme/checkout", 42, "cand0002")
            .expect("get_pr_approval")
            .expect("approval exists");
        assert_eq!(fetched, approval_rec);

        // Approval is strictly bound to commit SHA: unapproved commit returns None!
        assert!(store
            .get_pr_approval("acme/checkout", 42, "new_unapproved_sha")
            .expect("query unapproved sha")
            .is_none());

        // Unlock gate with recorded distinct Slack approver & sign ChangeLog entry
        let cfg = ForgewayConfig::from_toml_str(
            "[project]\nname = \"checkout\"\n[approval]\nmode = \"ask\"\n",
        )
        .unwrap();
        let mut bundle = sample_bundle(42, &fetched.commit_sha);
        if fetched.approved {
            bundle.approving_actor = Some(fetched.actor_handle.clone());
        }
        let gate_decision = evaluate_gate(&cfg, &bundle);
        assert_eq!(gate_decision.action, GateAction::AutoMergeAllowed);

        let receipt = sign_receipt(&signer, &bundle, gate_decision.clone()).unwrap();
        store.save_receipt(&receipt).unwrap();

        let changelog_entry = sign_changelog_entry(
            &signer,
            ChangeLogRecordInput {
                repo: bundle.repo.clone(),
                pr_number: bundle.pr_number,
                commit_sha: bundle.candidate_commit.clone(),
                what_changed: "Optimized checkout query plan".to_string(),
                why_changed: "Reduce tail latency on /v1/charge".to_string(),
                checks_ran: vec![
                    "tri_fork_replay".to_string(),
                    "ai_review_council".to_string(),
                ],
                ai_council_passed: true,
                approved_by: fetched.actor_handle.clone(),
                approval_source: fetched.source.clone(),
                gate_action: gate_decision.action,
                receipt_id: Some(receipt.receipt_id.clone()),
            },
        )
        .expect("sign_changelog_entry");

        store
            .save_changelog_entry(&changelog_entry)
            .expect("save_changelog_entry");
    }

    // Reopen SQLite database from disk and verify durable signed change-log & approval records
    let reopened = StateStore::open(&db_path).expect("reopen StateStore");
    let entries = reopened
        .list_changelog_entries(10)
        .expect("list_changelog_entries");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].approved_by, "sre-oncall");
    assert_eq!(entries[0].approval_source, "slack");
    assert!(
        verify_changelog_entry(&entries[0], &signer.public_key_hex())
            .expect("verify persisted signed changelog entry")
    );
}

#[test]
fn subsystem2_exported_types_are_send_sync_and_gitlab_url_encoding_is_strict() {
    fn assert_send_sync<T: Send + Sync + 'static>() {}

    assert_send_sync::<GitHubRestAdapter>();
    assert_send_sync::<GitLabRestAdapter>();
    assert_send_sync::<PrApprovalRecord>();
    assert_send_sync::<fw_forge_mcp::SlackApprovalDecision>();
    assert_send_sync::<fw_forge_mcp::CommentUpsertOutcome>();
    assert_send_sync::<fw_forge_mcp::OpenedPullRequest>();
    assert_send_sync::<fw_gate::AiCouncilReview>();
    assert_send_sync::<fw_gate::SignedChangeLogEntry>();

    assert_eq!(
        fw_forge_mcp::url_encode_gitlab_project("acme/platform/checkout").unwrap(),
        "acme%2Fplatform%2Fcheckout"
    );
    assert!(fw_forge_mcp::url_encode_gitlab_project("single-segment").is_err());
    assert!(fw_forge_mcp::url_encode_gitlab_project("acme/../etc").is_err());
}

const PLAN_MARKER: &str = "<!-- forgeway-plan:v1 dir=infra -->";

/// A fake GitHub issue-comments endpoint that pages its comments 30 at a time, as GitHub
/// does when a request names no page size.
struct PagedComments {
    comments: Vec<(u64, String)>,
    requested_pages: Vec<usize>,
    posts: usize,
    patches: Vec<u64>,
}

async fn paged_comment_server(state: Arc<Mutex<PagedComments>>) -> MockHttpServer {
    spawn_mock_server(move |method, pq, _headers, body| {
        let mut st = state.lock().unwrap();
        let (path, query) = pq.split_once('?').unwrap_or((pq.as_str(), ""));
        match (method.as_str(), path) {
            ("GET", "/repos/acme/infra/issues/7/comments") => {
                let page: usize = query
                    .strip_prefix("page=")
                    .map(|p| p.parse().unwrap())
                    .unwrap_or(1);
                st.requested_pages.push(page);
                let items: Vec<Value> = st
                    .comments
                    .iter()
                    .skip((page - 1) * 30)
                    .take(30)
                    .map(|(id, b)| json!({ "id": id, "body": b }))
                    .collect();
                (StatusCode::OK, Value::Array(items))
            }
            ("POST", "/repos/acme/infra/issues/7/comments") => {
                let payload: Value = serde_json::from_slice(&body).unwrap();
                st.posts += 1;
                let id = 9000 + st.posts as u64;
                st.comments
                    .push((id, payload["body"].as_str().unwrap().to_string()));
                (
                    StatusCode::CREATED,
                    json!({ "id": id, "html_url": format!("https://forge.example/c/{id}") }),
                )
            }
            ("PATCH", p) if p.starts_with("/repos/acme/infra/issues/comments/") => {
                let id: u64 = p.rsplit('/').next().unwrap().parse().unwrap();
                let payload: Value = serde_json::from_slice(&body).unwrap();
                st.patches.push(id);
                for (cid, b) in st.comments.iter_mut() {
                    if *cid == id {
                        *b = payload["body"].as_str().unwrap().to_string();
                    }
                }
                (
                    StatusCode::OK,
                    json!({ "id": id, "html_url": format!("https://forge.example/c/{id}") }),
                )
            }
            _ => (StatusCode::NOT_FOUND, json!({ "message": "Not Found" })),
        }
    })
    .await
}

#[tokio::test]
async fn marked_comment_beyond_the_first_page_is_updated_not_duplicated() {
    // 40 human comments, one of which quotes the marker mid-body; no Forgeway comment yet.
    let mut comments: Vec<(u64, String)> =
        (1..=40).map(|i| (i, format!("review note {i}"))).collect();
    comments[3].1 = format!("> as the bot said {PLAN_MARKER}\nthanks");
    let state = Arc::new(Mutex::new(PagedComments {
        comments,
        requested_pages: Vec::new(),
        posts: 0,
        patches: Vec::new(),
    }));
    let server = paged_comment_server(Arc::clone(&state)).await;
    let gh = GitHubRestAdapter::new(server.base_url(), "ghp_paging", "forgeway-test").unwrap();

    let first = gh
        .upsert_marked_comment("acme/infra", 7, PLAN_MARKER, "plan v1")
        .await
        .unwrap();
    assert!(first.created, "a quoted marker is not Forgeway's comment");
    {
        let st = state.lock().unwrap();
        assert_eq!(st.requested_pages, vec![1, 2]);
        assert_eq!(
            st.comments.last().unwrap().1,
            format!("{PLAN_MARKER}\nplan v1")
        );
    }

    // The new comment is the 41st, on page 2. A re-run must find it there and update it.
    let second = gh
        .upsert_marked_comment("acme/infra", 7, PLAN_MARKER, "plan v2")
        .await
        .unwrap();
    assert!(second.updated());
    assert_eq!(second.comment_id, first.comment_id);
    let st = state.lock().unwrap();
    assert_eq!(st.posts, 1);
    assert_eq!(st.patches, vec![first.comment_id]);
    assert_eq!(st.comments.len(), 41);
    assert_eq!(st.comments[40].1, format!("{PLAN_MARKER}\nplan v2"));
    assert_eq!(
        st.comments[3].1,
        format!("> as the bot said {PLAN_MARKER}\nthanks")
    );
}

#[tokio::test]
async fn markers_for_different_directories_are_different_comments() {
    let state = Arc::new(Mutex::new(PagedComments {
        comments: vec![(
            1,
            "<!-- forgeway-plan:v1 dir=infra/eu -->\nother plan".to_string(),
        )],
        requested_pages: Vec::new(),
        posts: 0,
        patches: Vec::new(),
    }));
    let server = paged_comment_server(Arc::clone(&state)).await;
    let gh = GitHubRestAdapter::new(server.base_url(), "ghp_dirs", "forgeway-test").unwrap();
    let out = gh
        .upsert_marked_comment("acme/infra", 7, PLAN_MARKER, "plan")
        .await
        .unwrap();
    assert!(out.created);
    assert!(state.lock().unwrap().patches.is_empty());

    let err = gh
        .upsert_marked_comment("acme/infra", 7, "forgeway-plan", "plan")
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("single-line HTML comment"),
        "{err}"
    );
}

#[tokio::test]
async fn get_pull_request_reads_number_state_head_and_base() {
    let server =
        spawn_mock_server(
            |method, pq, _headers, _body| match (method.as_str(), pq.as_str()) {
                ("GET", "/repos/acme/infra/pulls/7") => (
                    StatusCode::OK,
                    json!({
                        "number": 7,
                        "title": "Grow the pet",
                        "state": "open",
                        "html_url": "https://forge.example/acme/infra/pull/7",
                        "head": { "ref": "grow-pet", "sha": "abc1234" },
                        "base": { "ref": "main", "sha": "def5678" }
                    }),
                ),
                _ => (StatusCode::NOT_FOUND, json!({ "message": "Not Found" })),
            },
        )
        .await;
    let gh = GitHubRestAdapter::new(server.base_url(), "ghp_read", "forgeway-test").unwrap();
    let pr = gh.get_pull_request("acme/infra", 7).await.unwrap();
    assert_eq!(
        pr,
        fw_forge_mcp::PullRequestInfo {
            number: 7,
            title: "Grow the pet".to_string(),
            state: "open".to_string(),
            head_sha: "abc1234".to_string(),
            head_ref: "grow-pet".to_string(),
            base_ref: "main".to_string(),
            html_url: "https://forge.example/acme/infra/pull/7".to_string(),
        }
    );
    let missing = gh.get_pull_request("acme/infra", 8).await.unwrap_err();
    assert!(missing.to_string().contains("HTTP 404"), "{missing}");
}

#[tokio::test]
async fn github_token_is_absent_from_errors_even_when_the_server_echoes_it() {
    const TOKEN: &str = "ghp_secretValue0123456789";
    // A misbehaving proxy that echoes the request's Authorization header in its error body.
    let server = spawn_mock_server(|_method, _pq, headers, _body| {
        let auth = headers
            .iter()
            .find(|(k, _)| k == "authorization")
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        (
            StatusCode::UNAUTHORIZED,
            json!({ "message": format!("bad credentials: {auth}") }),
        )
    })
    .await;
    let gh = GitHubRestAdapter::new(server.base_url(), TOKEN, "forgeway-test").unwrap();

    let read_err = gh.get_pull_request("acme/infra", 7).await.unwrap_err();
    let write_err = gh
        .upsert_marked_comment("acme/infra", 7, PLAN_MARKER, "plan")
        .await
        .unwrap_err();
    for err in [&read_err, &write_err] {
        let shown = format!("{err} {err:?}");
        assert!(shown.contains("HTTP 401"), "{shown}");
        assert!(shown.contains("Bearer [REDACTED]"), "{shown}");
        assert!(!shown.contains(TOKEN), "{shown}");
    }
    assert!(!format!("{gh:?}").contains(TOKEN));
}

#[tokio::test]
async fn github_and_gitlab_tokens_are_redacted_on_2xx_wrong_typed_or_malformed_json() {
    const GH_TOKEN: &str = "ghp_200EchoSecret9876543210";
    const GL_TOKEN: &str = "glpat_200EchoSecret9876543210";

    // Misbehaving proxy returning HTTP 200 OK while echoing Authorization / PRIVATE-TOKEN
    // inside wrong-typed JSON fields (`{"number": "Bearer ghp_..."}` / `[{"id": "..."}]`).
    let typed_server = spawn_mock_server(|_method, pq, headers, _body| {
        let auth = headers
            .iter()
            .find(|(k, _)| k == "authorization")
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        let priv_tok = headers
            .iter()
            .find(|(k, _)| k == "private-token")
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        if pq.contains("/pulls/") {
            (StatusCode::OK, json!({ "number": auth }))
        } else if pq.contains("/merge_requests/") {
            (
                StatusCode::OK,
                json!([{ "id": format!("token={priv_tok}") }]),
            )
        } else {
            (StatusCode::OK, json!([{ "id": auth }]))
        }
    })
    .await;

    let gh = GitHubRestAdapter::new(typed_server.base_url(), GH_TOKEN, "forgeway-test").unwrap();
    let pr_err = gh.get_pull_request("acme/infra", 7).await.unwrap_err();
    let comment_err = gh
        .upsert_pr_proof_comment("acme/infra", 7, "proof summary")
        .await
        .unwrap_err();
    for err in [&pr_err, &comment_err] {
        let shown = format!("{err} {err:?}");
        assert!(shown.contains("[REDACTED]"), "{shown}");
        assert!(!shown.contains(GH_TOKEN), "{shown}");
    }

    let gl = GitLabRestAdapter::new(typed_server.base_url(), GL_TOKEN).unwrap();
    let gl_err = gl
        .upsert_pr_proof_comment("acme/infra", 7, "proof summary")
        .await
        .unwrap_err();
    let gl_shown = format!("{gl_err} {gl_err:?}");
    assert!(gl_shown.contains("[REDACTED]"), "{gl_shown}");
    assert!(!gl_shown.contains(GL_TOKEN), "{gl_shown}");

    // Also test HTTP 200 OK with raw malformed (non-JSON) bytes echoing the Bearer token.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let raw_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let svc = service_fn(|req: Request<Incoming>| async move {
                    let auth = req
                        .headers()
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let bad_body = format!("{{\"number\": \"{auth}");
                    Ok::<_, Infallible>(
                        Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "application/json")
                            .body(Full::new(Bytes::from(bad_body)))
                            .unwrap(),
                    )
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });

    let gh_raw =
        GitHubRestAdapter::new(format!("http://{raw_addr}"), GH_TOKEN, "forgeway-test").unwrap();
    let raw_err = gh_raw.get_pull_request("acme/infra", 7).await.unwrap_err();
    let raw_shown = format!("{raw_err} {raw_err:?}");
    assert!(!raw_shown.contains(GH_TOKEN), "{raw_shown}");

    // Transport `.send().await` failure when base path contains token must also redact GH_TOKEN.
    let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_addr = closed_listener.local_addr().unwrap();
    drop(closed_listener);
    let gh_closed = GitHubRestAdapter::new(
        format!("http://{closed_addr}/{GH_TOKEN}"),
        GH_TOKEN,
        "forgeway-test",
    )
    .unwrap()
    .with_max_retries(0);
    let transport_err = gh_closed
        .get_pull_request("acme/infra", 7)
        .await
        .unwrap_err();
    let transport_shown = format!("{transport_err} {transport_err:?}");
    assert!(!transport_shown.contains(GH_TOKEN), "{transport_shown}");
}

#[tokio::test]
async fn schemeless_api_base_url_is_rejected_before_any_network_connection() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let connections = Arc::new(AtomicUsize::new(0));
    let conn_clone = Arc::clone(&connections);
    tokio::spawn(async move {
        while listener.accept().await.is_ok() {
            conn_clone.fetch_add(1, Ordering::SeqCst);
        }
    });

    let schemeless_loopback = addr.to_string();
    for bad_url in [
        schemeless_loopback.as_str(),
        "127.0.0.1:8080",
        "github.corp.example/api/v3",
    ] {
        let gh_err = GitHubRestAdapter::new(bad_url, "ghp_no_cleartext_leak", "forgeway-test")
            .expect_err("schemeless GitHub api_base_url must be rejected");
        let gh_shown = format!("{gh_err} {gh_err:?}");
        assert!(!gh_shown.contains("ghp_no_cleartext_leak"), "{gh_shown}");

        let gl_err = GitLabRestAdapter::new(bad_url, "glpat_no_cleartext_leak")
            .expect_err("schemeless GitLab api_base_url must be rejected");
        let gl_shown = format!("{gl_err} {gl_err:?}");
        assert!(!gl_shown.contains("glpat_no_cleartext_leak"), "{gl_shown}");
    }

    tokio::task::yield_now().await;
    assert_eq!(connections.load(Ordering::SeqCst), 0);
}
