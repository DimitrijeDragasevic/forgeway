use std::convert::Infallible;
use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo};
use mf_forge_mcp::{
    compute_slack_signature, plan_marked_comment_upsert_for_author, post_slack_webhook,
    render_pr_proof_comment, GitHubRestAdapter, GitLabRestAdapter, McpServer, SlackReplayGuard,
    StateStore, MAX_JSONRPC_BATCH_LEN, MAX_STDIO_LINE_BYTES,
};
use mf_gate::{
    evaluate_gate, sign_changelog_entry, sign_receipt, ChangeLogRecordInput, ReceiptSigner,
};
use mf_protocol::{
    ApprovalMode, ExternalCheckSignal, ForkHandle, ForkSpec, GateAction, GateDecision,
    IacBlastRadiusReport, MakefastConfig, MakefastOperations, ProofBundleInput, ProtocolError,
    RiskLevel, SignedAuditReceipt, StorageBackendKind,
};
use serde_json::{json, Value};
use tokio::net::TcpListener;

struct DummyHandler;

impl MakefastOperations for DummyHandler {
    fn fork_create(&self, _spec: ForkSpec) -> Result<ForkHandle, ProtocolError> {
        Err(ProtocolError::Operation("unused".to_string()))
    }
    fn fork_list(&self) -> Result<Vec<ForkHandle>, ProtocolError> {
        Ok(Vec::new())
    }
    fn fork_destroy(&self, _fork_id: &str) -> Result<bool, ProtocolError> {
        Ok(false)
    }
    fn plan_score(&self, _raw_plan_json: &str) -> Result<IacBlastRadiusReport, ProtocolError> {
        Err(ProtocolError::Operation("unused".to_string()))
    }
    fn prove_evaluate(
        &self,
        _bundle: ProofBundleInput,
    ) -> Result<(GateDecision, SignedAuditReceipt, String), ProtocolError> {
        Err(ProtocolError::Operation("unused".to_string()))
    }
    fn receipt_verify(
        &self,
        _receipt: &SignedAuditReceipt,
        _public_key_hex: &str,
    ) -> Result<bool, ProtocolError> {
        Ok(false)
    }
}

#[tokio::test]
async fn sec_c9_mcp_oauth_fails_closed_without_validator_and_caps_batch_size() {
    // 1. OAuth resource metadata configured WITHOUT bearer_token or bearer_validator MUST fail closed!
    let srv_oauth_only = Arc::new(
        McpServer::new(Arc::new(DummyHandler))
            .with_oauth_resource_metadata("https://idp.example.com", "https://mcp.example.com/mcp"),
    );
    let handle = srv_oauth_only
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start mcp server");
    let base = format!("http://{}", handle.local_addr());
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();

    let prm = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base}/.well-known/oauth-protected-resource"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(prm.status(), StatusCode::OK);

    let unauth = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base}/mcp"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "Bearer any-token")
                .body(Full::new(Bytes::from(
                    r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        unauth.status(),
        StatusCode::UNAUTHORIZED,
        "OAuth metadata without validator must fail closed with 401"
    );
    handle.shutdown().await;

    // 2. JSON-RPC batch exceeding MAX_JSONRPC_BATCH_LEN is rejected
    let srv_open = Arc::new(McpServer::new(Arc::new(DummyHandler)));
    let handle2 = srv_open
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start open mcp server");
    let base2 = format!("http://{}", handle2.local_addr());
    let oversized_batch: Vec<Value> = (0..=MAX_JSONRPC_BATCH_LEN)
        .map(|i| json!({"jsonrpc": "2.0", "id": i, "method": "tools/list"}))
        .collect();
    let batch_resp = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base2}/mcp"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Full::new(Bytes::from(
                    serde_json::to_vec(&oversized_batch).unwrap(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    let batch_body = batch_resp.into_body().collect().await.unwrap().to_bytes();
    let batch_val: Value = serde_json::from_slice(&batch_body).unwrap();
    assert!(
        batch_val.get("error").is_some(),
        "batch > MAX_JSONRPC_BATCH_LEN must return JSON-RPC error: {batch_val}"
    );
    handle2.shutdown().await;
}

#[test]
fn m5_stdio_line_cap_and_store_append_only_and_fork_limit() {
    // 1. serve_stdio rejects lines exceeding MAX_STDIO_LINE_BYTES
    let srv = McpServer::new(Arc::new(DummyHandler));
    let mut huge = vec![b'a'; MAX_STDIO_LINE_BYTES + 128];
    huge.push(b'\n');
    let mut output = Vec::new();
    let err = srv
        .serve_stdio(Cursor::new(huge), &mut output)
        .expect_err("oversized stdio frame must be rejected");
    assert!(
        err.to_string().contains("exceeded"),
        "expected exceeded limit error, got: {err}"
    );

    // 2. StateStore append-only receipts & changelog + bounded list_forks
    let store = StateStore::open_in_memory().expect("open store");
    let signer = ReceiptSigner::generate();
    let bundle = ProofBundleInput {
        repo: "acme/app".to_string(),
        pr_number: Some(1),
        base_commit: "base".to_string(),
        candidate_commit: "cand".to_string(),
        change_category: None,
        environment: None,
        triggering_actor: "alice".to_string(),
        approving_actor: Some("bob".to_string()),
        tri_fork: None,
        browser: None,
        iac: None,
        sql_lint: None,
        external_signals: vec![ExternalCheckSignal {
            source: "ci-tests".to_string(),
            passed: true,
            raised_risk: Some(RiskLevel::Low),
            summary: "ok".to_string(),
        }],
    };
    let decision = evaluate_gate(&MakefastConfig::named("app"), &bundle);
    let receipt = sign_receipt(&signer, &bundle, decision).unwrap();
    store.save_receipt(&receipt).expect("initial save_receipt");
    // Re-saving identical receipt is idempotent
    store
        .save_receipt(&receipt)
        .expect("idempotent save_receipt");
    // Overwriting same receipt_id with mutated payload is rejected!
    let mut tampered = receipt.clone();
    tampered.statement_sha256 = "0".repeat(64);
    assert!(
        store.save_receipt(&tampered).is_err(),
        "append-only store must reject overwriting receipt_id with differing payload"
    );

    let cl = sign_changelog_entry(
        &signer,
        ChangeLogRecordInput {
            repo: "acme/app".to_string(),
            pr_number: Some(1),
            commit_sha: "cand".to_string(),
            what_changed: "t".to_string(),
            why_changed: "s".to_string(),
            checks_ran: vec!["ci-tests".to_string()],
            ai_council_passed: true,
            approved_by: "bob".to_string(),
            approval_source: "github".to_string(),
            gate_action: GateAction::AutoMergeAllowed,
            receipt_id: Some(receipt.receipt_id.clone()),
        },
    )
    .unwrap();
    store.save_changelog_entry(&cl).expect("save changelog");
    store
        .save_changelog_entry(&cl)
        .expect("idempotent changelog");
    let mut cl_mut = cl.clone();
    cl_mut.why_changed = "tampered".to_string();
    assert!(
        store.save_changelog_entry(&cl_mut).is_err(),
        "append-only store must reject overwriting changelog entry_id"
    );

    // Bounded list_forks_with_limit
    for i in 0..5 {
        store
            .upsert_fork(&ForkHandle {
                fork_id: format!("fk-{i}"),
                created_at_utc: format!("2026-12-07T00:00:0{i}Z"),
                source_dir: "/tmp/golden".to_string(),
                fork_dir: format!("/tmp/fk-{i}"),
                backend_used: StorageBackendKind::ApfsClone,
                duration_ms: 1,
                physical_delta_bytes: 0,
                logical_bytes: 0,
                db_port: None,
                virtual_time_offset_sec: 0,
                network_sealed: true,
                egress_stub_endpoint: None,
                masking: None,
            })
            .unwrap();
    }
    assert_eq!(store.list_forks_with_limit(2).unwrap().len(), 2);
}

#[tokio::test]
async fn new_09_and_m2_forge_client_https_merge_safety_token_expiry_and_author_guard() {
    // 1. Non-loopback http:// rejected on GitHub & GitLab adapters
    assert!(GitHubRestAdapter::new("http://api.github.com", "tok", "mf-test/1.0").is_err());
    assert!(GitLabRestAdapter::new("http://gitlab.com/api/v4", "tok").is_err());

    // 2. Expired GitHub App installation token rejected before hitting network
    let expired_gh = GitHubRestAdapter::new("https://api.github.com", "ghs_expired", "mf-test/1.0")
        .unwrap()
        .with_token_expires_at(chrono::Utc::now() - chrono::Duration::seconds(60));
    assert!(expired_gh.is_token_expired());
    let exp_err = expired_gh
        .get_pull_request("acme/app", 1)
        .await
        .expect_err("expired installation token must be rejected");
    assert!(exp_err.to_string().contains("expired"));

    // 3. Author verification in plan_marked_comment_upsert_for_author ignores attacker's spoofed marker
    let existing = vec![
        (
            10u64,
            Some("evil-user".to_string()),
            "<!-- makefast:proof:v1 -->\nSpoofed by attacker".to_string(),
        ),
        (
            11u64,
            Some("makefast-bot".to_string()),
            "<!-- makefast:proof:v1 -->\nOfficial bot comment".to_string(),
        ),
    ];
    let plan = plan_marked_comment_upsert_for_author(
        &existing,
        "<!-- makefast:proof:v1 -->",
        Some("makefast-bot"),
        "<!-- makefast:proof:v1 -->\nUpdated",
    );
    assert_eq!(
        plan,
        mf_forge_mcp::CommentUpsertPlan::Update {
            comment_id: 11,
            body: "<!-- makefast:proof:v1 -->\nUpdated".to_string(),
        }
    );

    // 4. Untrusted Markdown escaped in proof comment
    let bundle = ProofBundleInput {
        repo: "acme/app".to_string(),
        pr_number: Some(9),
        base_commit: "main".to_string(),
        candidate_commit: "abc123\n[phish](https://evil.test)<script>".to_string(),
        change_category: None,
        environment: None,
        triggering_actor: "dev".to_string(),
        approving_actor: None,
        tri_fork: None,
        browser: None,
        iac: None,
        sql_lint: None,
        external_signals: Vec::new(),
    };
    let dec = GateDecision {
        action: GateAction::AutoMergeAllowed,
        effective_mode: ApprovalMode::Auto,
        computed_risk: RiskLevel::Low,
        checks_passed: true,
        distinct_approver_satisfied: true,
        reasons: vec!["<img src=x onerror=alert(1)>".to_string()],
    };
    let md = render_pr_proof_comment(&bundle, &dec, None);
    assert!(!md.contains("<script>"));
    assert!(!md.contains("<img src=x"));

    // 5. Merge PUT must NOT retry on 500 AND must fail closed on missing `merged` field
    let merge_attempts = Arc::new(AtomicUsize::new(0));
    let attempts_clone = Arc::clone(&merge_attempts);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv_task = tokio::spawn(async move {
        for _ in 0..2 {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let attempts = Arc::clone(&attempts_clone);
            tokio::spawn(async move {
                let svc = service_fn(move |_req: Request<Incoming>| {
                    let attempts = Arc::clone(&attempts);
                    async move {
                        let n = attempts.fetch_add(1, Ordering::SeqCst) + 1;
                        let resp = if n == 1 {
                            Response::builder()
                                .status(StatusCode::INTERNAL_SERVER_ERROR)
                                .body(Full::new(Bytes::from(r#"{"message":"boom"}"#)))
                                .unwrap()
                        } else {
                            // 200 OK without `merged` boolean field -> must fail closed (false)!
                            Response::builder()
                                .status(StatusCode::OK)
                                .body(Full::new(Bytes::from(r#"{"sha":"abc"}"#)))
                                .unwrap()
                        };
                        Ok::<_, Infallible>(resp)
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });

    let gh = GitHubRestAdapter::new(format!("http://{addr}"), "ghp_test", "mf-test/1.0").unwrap();
    let err = gh
        .merge_pull_request_if_allowed("acme/app", 9, "merge", &dec)
        .await
        .expect_err("500 on merge PUT must fail without retrying");
    assert!(
        err.to_string().contains("500"),
        "expected 500 error, got {err}"
    );
    assert_eq!(
        merge_attempts.load(Ordering::SeqCst),
        1,
        "non-idempotent merge PUT must never be retried"
    );

    let merged = gh
        .merge_pull_request_if_allowed("acme/app", 9, "merge", &dec)
        .await
        .expect("200 OK without merged field");
    assert!(!merged, "missing `merged` field must fail closed to false");
    srv_task.abort();
}

#[tokio::test]
async fn h9_slack_replay_guard_and_webhook_url_redaction() {
    let secret = b"slack-signing-secret";
    let body = b"payload=%7B%7D";
    let ts = "1733500000";
    let sig = compute_slack_signature(secret, ts, body);

    let guard = SlackReplayGuard::new(64);
    assert!(guard.verify_and_record(secret, ts, &sig, body, 300, 1733500010));
    // Replaying the exact same signed request within the skew window MUST fail!
    assert!(!guard.verify_and_record(secret, ts, &sig, body, 300, 1733500020));
    // Stale timestamp MUST fail!
    assert!(!guard.verify_and_record(secret, "1733400000", &sig, body, 300, 1733500020));

    // Non-loopback http:// Slack webhook rejected AND secret path segments scrubbed from error!
    let secret_url = "http://hooks.slack.com/services/T000SECRET/B000SECRET/XYZ999TOKEN";
    let err = post_slack_webhook(secret_url, &json!({"text": "hi"}))
        .await
        .expect_err("non-loopback http Slack webhook must be rejected");
    let msg = err.to_string();
    assert!(!msg.contains("T000SECRET"), "secret leaked in error: {msg}");
    assert!(!msg.contains("B000SECRET"), "secret leaked in error: {msg}");
    assert!(
        !msg.contains("XYZ999TOKEN"),
        "secret leaked in error: {msg}"
    );
}
