//! Slice 6 integration tests for `mf-gate`:
//! - Approval governance (`Auto`, `Ask`, `Propose`, environment & category overrides,
//!   SOC 2 separation-of-duties / self-approval rejection)
//! - Multi-provider live AI Review Council (`OpenAiCompatible`, `AnthropicMessages`,
//!   `AwsBedrockConverse`, `GcpVertexAi`) over real local TLS 1.3 and HTTP mock servers,
//!   proving deterministic static risk floor preservation
//! - `SignedChangeLogEntry` Ed25519 signing, verification, and tamper detection

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::header::CONTENT_TYPE;
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_gate::{
    evaluate_ai_council_live, evaluate_gate, lint_sql_migrations, score_plan_json,
    sign_changelog_entry, verify_changelog_entry, AiCouncilLlmConfig, AiCouncilProviderKind,
    AiReviewInput, ChangeLogRecordInput, ReceiptSigner, ReviewerRole, SignedChangeLogEntry,
};
use mf_protocol::{
    ApprovalMode, ExternalCheckSignal, GateAction, IacBlastRadiusReport, MakefastConfig,
    ProofBundleInput, ResourceActionCounts, RiskLevel,
};
use rcgen::CertifiedKey;
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

fn sample_config(toml_body: &str) -> MakefastConfig {
    let raw = format!("[project]\nname = \"slice6-orders\"\n\n{toml_body}\n");
    MakefastConfig::from_toml_str(&raw).expect("valid makefast config")
}

fn clean_bundle() -> ProofBundleInput {
    ProofBundleInput {
        repo: "acme/orders-api".to_string(),
        pr_number: Some(601),
        base_commit: "1111aaaa2222bbbb".to_string(),
        candidate_commit: "3333cccc4444dddd".to_string(),
        change_category: Some("backend".to_string()),
        environment: None,
        triggering_actor: "makefast-bot".to_string(),
        approving_actor: None,
        tri_fork: None,
        browser: None,
        iac: None,
        sql_lint: Some(mf_protocol::SqlMigrationLintReport {
            files_checked: 1,
            statements_checked: 1,
            findings: Vec::new(),
            risk_floor: RiskLevel::Low,
            passed: true,
        }),
        external_signals: Vec::new(),
    }
}

fn generate_tls13_server() -> (TlsAcceptor, Vec<u8>) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let CertifiedKey { cert, key_pair } =
        rcgen::generate_simple_self_signed(vec!["localhost".to_string(), "127.0.0.1".to_string()])
            .expect("generate self-signed cert");

    let ca_pem = cert.pem().into_bytes();
    let cert_der = cert.der().clone();
    let priv_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_pair.serialize_der()));

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut server_cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("enforce TLS 1.3")
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], priv_key)
        .expect("valid cert");
    server_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];

    (TlsAcceptor::from(Arc::new(server_cfg)), ca_pem)
}

#[test]
fn approval_mode_auto_merges_only_when_checks_pass_and_risk_is_low() {
    let cfg = sample_config("[approval]\nmode = \"auto\"\n");

    // 1. All checks pass + Low risk -> AutoMergeAllowed
    let clean = clean_bundle();
    let d_low = evaluate_gate(&cfg, &clean);
    assert_eq!(d_low.effective_mode, ApprovalMode::Auto);
    assert_eq!(d_low.computed_risk, RiskLevel::Low);
    assert!(d_low.checks_passed);
    assert_eq!(d_low.action, GateAction::AutoMergeAllowed);

    // 2. Checks pass, but risk is High (IAM change) and no human approval -> AwaitHumanApproval
    let mut high_risk = clean_bundle();
    high_risk.iac = Some(IacBlastRadiusReport {
        engine: "opentofu".to_string(),
        actions: ResourceActionCounts {
            update: 1,
            ..Default::default()
        },
        destructive_resources: Vec::new(),
        iam_or_network_changes: vec!["aws_iam_role_policy.orders".to_string()],
        estimated_monthly_delta_usd: 0.0,
        risk_floor: RiskLevel::High,
        passed_policy: true,
    });
    let d_high = evaluate_gate(&cfg, &high_risk);
    assert_eq!(d_high.effective_mode, ApprovalMode::Auto);
    assert_eq!(d_high.computed_risk, RiskLevel::High);
    assert!(d_high.checks_passed);
    assert_eq!(d_high.action, GateAction::AwaitHumanApproval);

    // 3. Failing check -> BlockedFailedChecks even in Auto mode
    let mut failing = clean_bundle();
    failing.external_signals.push(ExternalCheckSignal {
        source: "unit-tests".to_string(),
        passed: false,
        raised_risk: Some(RiskLevel::Low),
        summary: "2 tests failed".to_string(),
    });
    let d_fail = evaluate_gate(&cfg, &failing);
    assert_eq!(d_fail.effective_mode, ApprovalMode::Auto);
    assert!(!d_fail.checks_passed);
    assert_eq!(d_fail.action, GateAction::BlockedFailedChecks);
}

#[test]
fn approval_mode_ask_requires_distinct_human_approver_and_rejects_self_approval() {
    let cfg = sample_config("[approval]\nmode = \"ask\"\nrequire_distinct_approver = true\n");

    // 1. Unapproved -> AwaitHumanApproval
    let mut bundle = clean_bundle();
    bundle.triggering_actor = "alice".to_string();
    bundle.approving_actor = None;
    let d_wait = evaluate_gate(&cfg, &bundle);
    assert_eq!(d_wait.effective_mode, ApprovalMode::Ask);
    assert!(!d_wait.distinct_approver_satisfied);
    assert_eq!(d_wait.action, GateAction::AwaitHumanApproval);

    // 2. Exact self-approval -> BlockedSelfApproval
    bundle.approving_actor = Some("alice".to_string());
    let d_self = evaluate_gate(&cfg, &bundle);
    assert!(!d_self.distinct_approver_satisfied);
    assert_eq!(d_self.action, GateAction::BlockedSelfApproval);

    // 3. Case/prefix-spoofed self-approval (`@Alice`) -> BlockedSelfApproval
    bundle.approving_actor = Some("@Alice".to_string());
    let d_self_case = evaluate_gate(&cfg, &bundle);
    assert!(!d_self_case.distinct_approver_satisfied);
    assert_eq!(d_self_case.action, GateAction::BlockedSelfApproval);

    // 4. Distinct human approver -> AutoMergeAllowed
    bundle.approving_actor = Some("bob-reviewer".to_string());
    let d_ok = evaluate_gate(&cfg, &bundle);
    assert!(d_ok.distinct_approver_satisfied);
    assert_eq!(d_ok.action, GateAction::AutoMergeAllowed);
}

#[test]
fn approval_mode_propose_never_opens_or_merges_automatically() {
    let cfg = sample_config("[approval]\nmode = \"propose\"\n");

    // Even with Low risk, all checks passing, and a distinct human approver -> ProposeOnly!
    let mut bundle = clean_bundle();
    bundle.approving_actor = Some("staff-engineer".to_string());
    let d_propose = evaluate_gate(&cfg, &bundle);
    assert_eq!(d_propose.effective_mode, ApprovalMode::Propose);
    assert_eq!(d_propose.computed_risk, RiskLevel::Low);
    assert!(d_propose.checks_passed);
    assert_eq!(d_propose.action, GateAction::ProposeOnly);

    // Failing check in Propose mode still reports BlockedFailedChecks (never merges).
    bundle.sql_lint = Some(lint_sql_migrations(&[(
        "004_drop.sql".to_string(),
        "DROP TABLE invoices;".to_string(),
    )]));
    let d_fail = evaluate_gate(&cfg, &bundle);
    assert_eq!(d_fail.effective_mode, ApprovalMode::Propose);
    assert!(!d_fail.checks_passed);
    assert_eq!(d_fail.action, GateAction::BlockedFailedChecks);
}

#[test]
fn environment_and_category_overrides_resolve_accurately() {
    let cfg = sample_config(
        r#"
[approval]
mode = "propose"

[approval.overrides]
staging = "auto"
production = "ask"
dependencies = "auto"
"#,
    );

    // Staging -> auto -> Low risk auto-merges
    let mut staging_bundle = clean_bundle();
    staging_bundle.environment = Some("staging".to_string());
    let d_staging = evaluate_gate(&cfg, &staging_bundle);
    assert_eq!(d_staging.effective_mode, ApprovalMode::Auto);
    assert_eq!(d_staging.action, GateAction::AutoMergeAllowed);

    // Production -> ask -> awaits distinct human approval even when category is `dependencies`
    let mut prod_deps = clean_bundle();
    prod_deps.change_category = Some("dependencies".to_string());
    prod_deps.environment = Some("production".to_string());
    let d_prod = evaluate_gate(&cfg, &prod_deps);
    assert_eq!(d_prod.effective_mode, ApprovalMode::Ask);
    assert_eq!(d_prod.action, GateAction::AwaitHumanApproval);

    // Dependencies without environment override -> auto
    let mut deps_only = clean_bundle();
    deps_only.change_category = Some("dependencies".to_string());
    let d_deps = evaluate_gate(&cfg, &deps_only);
    assert_eq!(d_deps.effective_mode, ApprovalMode::Auto);
    assert_eq!(d_deps.action, GateAction::AutoMergeAllowed);

    // No matching override -> falls back to default `propose`
    let fallback = clean_bundle();
    let d_default = evaluate_gate(&cfg, &fallback);
    assert_eq!(d_default.effective_mode, ApprovalMode::Propose);
    assert_eq!(d_default.action, GateAction::ProposeOnly);
}

#[tokio::test]
async fn live_ai_council_supports_all_four_providers_over_tls_and_http_and_preserves_static_floor()
{
    let (tls_acceptor, ca_pem) = generate_tls13_server();
    let tls_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind TLS");
    let tls_addr: SocketAddr = tls_listener.local_addr().expect("tls local_addr");

    let http_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind HTTP");
    let http_addr: SocketAddr = http_listener.local_addr().expect("http local_addr");

    let observed_paths: Arc<Mutex<BTreeSet<String>>> = Arc::new(Mutex::new(BTreeSet::new()));
    let paths_tls = Arc::clone(&observed_paths);
    let paths_http = Arc::clone(&observed_paths);

    // Spawn mock TLS 1.3 multi-provider server (handles OpenAI, Anthropic, Bedrock, Vertex)
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = tls_listener.accept().await else {
                break;
            };
            let acceptor = tls_acceptor.clone();
            let paths = Arc::clone(&paths_tls);
            tokio::spawn(async move {
                let Ok(tls_stream) = acceptor.accept(tcp).await else {
                    return;
                };
                let io = TokioIo::new(tls_stream);
                let svc = service_fn(move |req: Request<Incoming>| {
                    let paths = Arc::clone(&paths);
                    async move { handle_multi_provider_request(req, paths, true).await }
                });
                let _ = http1::Builder::new().serve_connection(io, svc).await;
            });
        }
    });

    // Spawn mock plain HTTP server (returns empty `{"findings":[]}` to test static floor preservation)
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = http_listener.accept().await else {
                break;
            };
            let paths = Arc::clone(&paths_http);
            tokio::spawn(async move {
                let io = TokioIo::new(tcp);
                let svc = service_fn(move |req: Request<Incoming>| {
                    let paths = Arc::clone(&paths);
                    async move { handle_multi_provider_request(req, paths, false).await }
                });
                let _ = http1::Builder::new().serve_connection(io, svc).await;
            });
        }
    });

    let cases: [(&str, AiCouncilProviderKind, &str, &str); 4] = [
        (
            "openai",
            AiCouncilProviderKind::OpenAiCompatible,
            "gpt-4.1",
            "/v1/chat/completions",
        ),
        (
            "anthropic",
            AiCouncilProviderKind::AnthropicMessages,
            "claude-sonnet-4-20250514",
            "/v1/messages",
        ),
        (
            "bedrock",
            AiCouncilProviderKind::AwsBedrockConverse,
            "anthropic.claude-3-5-sonnet-20241022-v2:0",
            "/model/anthropic.claude-3-5-sonnet-20241022-v2:0/converse",
        ),
        (
            "vertex",
            AiCouncilProviderKind::GcpVertexAi,
            "gemini-2.5-pro",
            "/v1/models/gemini-2.5-pro:generateContent",
        ),
    ];

    // Part A: TLS 1.3 live council across all 4 providers detecting an LLM-only High Security finding.
    let bundle = clean_bundle();
    let input = AiReviewInput::new(&bundle).with_diff_patch(
        "diff --git a/src/auth.rs b/src/auth.rs\n--- a/src/auth.rs\n+++ b/src/auth.rs\n@@ -1 +1 @@\n+pub fn allow_all() -> bool { true }\n",
    );

    for (label, provider_kind, model, expected_path) in cases {
        let cfg = AiCouncilLlmConfig::new(
            format!("https://localhost:{}", tls_addr.port()),
            format!("test-token-{label}"),
            model,
            provider_kind,
        )
        .with_root_cert_pem(ca_pem.clone());

        let review = evaluate_ai_council_live(&input, &cfg)
            .await
            .unwrap_or_else(|e| panic!("TLS live council failed for {label}: {e}"));

        assert!(
            !review.passed,
            "{label} council should fail on High LLM security finding"
        );
        assert_eq!(review.max_severity, RiskLevel::High);
        assert!(review
            .findings
            .iter()
            .any(|f| f.role == ReviewerRole::Security && f.rule_id == "LLM-SEC-001" && f.blocking));
        assert!(
            observed_paths.lock().unwrap().contains(expected_path),
            "expected {label} to call path `{expected_path}`"
        );
    }

    // Part B: Plain HTTP server returning empty `{"findings":[]}` for all 4 providers MUST NOT
    // downgrade below the deterministic static risk floor (SQL DROP TABLE + destructive IaC delete).
    let mut static_hazard_bundle = clean_bundle();
    static_hazard_bundle.sql_lint = Some(lint_sql_migrations(&[(
        "010_drop_orders.sql".to_string(),
        "DROP TABLE orders_archive;".to_string(),
    )]));
    static_hazard_bundle.iac = Some(
        score_plan_json(
            r#"{
                "terraform_version": "1.8.0",
                "resource_changes": [{
                    "address": "aws_db_instance.orders_primary",
                    "type": "aws_db_instance",
                    "change": {
                        "actions": ["delete"],
                        "before": { "instance_class": "db.r6g.large" },
                        "after": null
                    }
                }]
            }"#,
            None,
        )
        .unwrap(),
    );
    let hazard_input = AiReviewInput::new(&static_hazard_bundle);

    for (label, provider_kind, model, _) in cases {
        let cfg = AiCouncilLlmConfig::new(
            format!("http://127.0.0.1:{}", http_addr.port()),
            format!("test-token-{label}"),
            model,
            provider_kind,
        );

        let review = evaluate_ai_council_live(&hazard_input, &cfg)
            .await
            .unwrap_or_else(|e| panic!("HTTP live council failed for {label}: {e}"));

        assert!(
            !review.passed,
            "{label} empty LLM response must NEVER clear static SQL/IaC floor"
        );
        assert_eq!(review.max_severity, RiskLevel::Critical);
        assert!(review
            .findings
            .iter()
            .any(|f| f.rule_id == "MF-REL-005" && f.blocking));
        assert!(review
            .findings
            .iter()
            .any(|f| f.rule_id == "MF-COST-001" && f.blocking));
    }

    // Part C: Vertex AI full publisher resource model path (`projects/.../models/...`).
    let vertex_full_model =
        "projects/acme-prod/locations/us-central1/publishers/google/models/gemini-2.5-pro";
    let vertex_full_cfg = AiCouncilLlmConfig::new(
        format!("https://localhost:{}", tls_addr.port()),
        "test-token-vertex-full",
        vertex_full_model,
        AiCouncilProviderKind::GcpVertexAi,
    )
    .with_root_cert_pem(ca_pem);

    let full_review = evaluate_ai_council_live(&input, &vertex_full_cfg)
        .await
        .expect("Vertex AI full resource path should succeed");
    assert!(!full_review.passed);
    assert!(observed_paths
        .lock()
        .unwrap()
        .contains(&format!("/v1/{vertex_full_model}:generateContent")));
}

async fn handle_multi_provider_request(
    req: Request<Incoming>,
    paths: Arc<Mutex<BTreeSet<String>>>,
    emit_security_finding: bool,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let path = req.uri().path().to_string();
    let role = req
        .headers()
        .get("x-makefast-council-role")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let has_auth_header = req.headers().contains_key("authorization");
    let has_x_api_key = req.headers().contains_key("x-api-key");

    let body_bytes = req
        .into_body()
        .collect()
        .await
        .expect("collect req body")
        .to_bytes();
    let body_json: Value = serde_json::from_slice(&body_bytes).expect("valid JSON request body");

    paths.lock().unwrap().insert(path.clone());

    let reply_obj = if emit_security_finding && role == "security" {
        json!({
            "findings": [{
                "rule_id": "LLM-SEC-001",
                "severity": "high",
                "file_path": "src/auth.rs",
                "title": "Unconditional allow_all bypass",
                "rationale": "Returning true unconditionally disables authorization enforcement."
            }]
        })
    } else {
        json!({ "findings": [] })
    };
    let reply_text = serde_json::to_string(&reply_obj).unwrap();

    let response_envelope = if path == "/v1/chat/completions" {
        assert!(has_auth_header, "OpenAI request must send Authorization");
        assert!(body_json["messages"].is_array());
        json!({
            "id": "chatcmpl-slice6",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": reply_text },
                "finish_reason": "stop"
            }]
        })
    } else if path == "/v1/messages" {
        assert!(has_x_api_key, "Anthropic request must send x-api-key");
        assert!(body_json["system"].is_string());
        json!({
            "id": "msg_slice6",
            "type": "message",
            "role": "assistant",
            "content": [{ "type": "text", "text": reply_text }]
        })
    } else if path.starts_with("/model/") && path.ends_with("/converse") {
        assert!(has_auth_header, "Bedrock request must send Authorization");
        assert!(body_json["system"][0]["text"].is_string());
        assert!(body_json["messages"][0]["content"][0]["text"].is_string());
        assert!(body_json["inferenceConfig"]["maxTokens"].is_u64());
        json!({
            "output": {
                "message": {
                    "role": "assistant",
                    "content": [{ "text": reply_text }]
                }
            },
            "stopReason": "end_turn"
        })
    } else if path.ends_with(":generateContent") {
        assert!(has_auth_header, "Vertex AI request must send Authorization");
        assert!(body_json["systemInstruction"]["parts"][0]["text"].is_string());
        assert!(body_json["contents"][0]["parts"][0]["text"].is_string());
        assert!(body_json["generationConfig"]["maxOutputTokens"].is_u64());
        json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{ "text": reply_text }]
                },
                "finishReason": "STOP"
            }]
        })
    } else {
        panic!("unexpected council endpoint path `{path}`");
    };

    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(
            serde_json::to_vec(&response_envelope).unwrap(),
        )))
        .unwrap())
}

#[test]
fn signed_changelog_entry_ed25519_signing_and_tamper_detection() {
    let signer = ReceiptSigner::generate();
    let other_signer = ReceiptSigner::generate();

    let entry: SignedChangeLogEntry = sign_changelog_entry(
        &signer,
        ChangeLogRecordInput {
            repo: "acme/orders-api".to_string(),
            pr_number: Some(601),
            commit_sha: "3333cccc4444dddd".to_string(),
            what_changed: "Enforce tenant check on order cancellation endpoint".to_string(),
            why_changed: "Remediate authorization boundary audit item".to_string(),
            checks_ran: vec![
                "ai_review_council".to_string(),
                "sql_migration_lint".to_string(),
                "iac_blast_radius".to_string(),
            ],
            ai_council_passed: true,
            approved_by: "staff-reviewer".to_string(),
            approval_source: "github-review".to_string(),
            gate_action: GateAction::AutoMergeAllowed,
            receipt_id: Some("rcpt-slice6-001".to_string()),
        },
    )
    .expect("sign changelog entry");

    assert!(verify_changelog_entry(&entry, &signer.public_key_hex()).unwrap());
    assert!(!verify_changelog_entry(&entry, &other_signer.public_key_hex()).unwrap());

    // Tampering with any covered field invalidates the Ed25519 signature.
    let mut tampered_who = entry.clone();
    tampered_who.approved_by = "makefast-bot".to_string();
    assert!(!verify_changelog_entry(&tampered_who, &signer.public_key_hex()).unwrap());

    let mut tampered_why = entry.clone();
    tampered_why.why_changed = "Bypassed review".to_string();
    assert!(!verify_changelog_entry(&tampered_why, &signer.public_key_hex()).unwrap());

    let mut tampered_action = entry.clone();
    tampered_action.gate_action = GateAction::BlockedSelfApproval;
    assert!(!verify_changelog_entry(&tampered_action, &signer.public_key_hex()).unwrap());

    let mut tampered_sig = entry.clone();
    tampered_sig.signature_hex = "ff".repeat(64);
    assert!(!verify_changelog_entry(&tampered_sig, &signer.public_key_hex()).unwrap());
}
