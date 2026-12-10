//! Integration tests for Subsystem 2 in `mf-gate`:
//! Multi-Role AI Review Council (`ai_review`) and Ed25519 Signed Change Log (`changelog`).

use mf_gate::{
    evaluate_ai_council, evaluate_gate, lint_sql_migrations, merge_external_role_findings,
    parse_external_role_findings_json, score_plan_json, sign_changelog_entry,
    verify_changelog_entry, AiReviewFinding, AiReviewInput, ChangeLogRecordInput, ReceiptSigner,
    ReviewerRole,
};
use mf_protocol::{
    BrowserProofReport, BrowserRouteProof, DbLockProof, FlakeVerdict, GateAction,
    IacBlastRadiusReport, MakefastConfig, ProofBundleInput, ResourceActionCounts, RiskLevel,
    TriForkProofReport,
};

fn clean_bundle() -> ProofBundleInput {
    ProofBundleInput {
        repo: "acme/checkout-api".to_string(),
        pr_number: Some(88),
        base_commit: "1111aaaa".to_string(),
        candidate_commit: "2222bbbb".to_string(),
        change_category: Some("backend".to_string()),
        environment: Some("production".to_string()),
        triggering_actor: "makefast-agent".to_string(),
        approving_actor: Some("principal-eng".to_string()),
        tri_fork: Some(TriForkProofReport {
            total_exchanges: 64,
            identical_count: 64,
            auto_masked_noise_paths: Vec::new(),
            deltas: Vec::new(),
            breaking_deltas: 0,
            base_5xx_count: 0,
            candidate_5xx_count: 0,
            base_sql_queries: 128,
            candidate_sql_queries: 128,
            db_lock_proof: Some(DbLockProof {
                migration_files_applied: 1,
                max_access_exclusive_ms: 12,
                max_allowed_lock_ms: 250,
                blocked_queries_observed: 0,
                passed: true,
            }),
            passed: true,
        }),
        browser: Some(BrowserProofReport {
            seed: 0x4d41_4b45_4641_5354,
            viewport: (1280, 720),
            routes_checked: 3,
            pixel_identical_routes: 3,
            true_regressions: 0,
            flakes_quarantined: 0,
            route_proofs: Vec::new(),
            passed: true,
        }),
        iac: Some(IacBlastRadiusReport {
            engine: "opentofu".to_string(),
            actions: ResourceActionCounts {
                create: 1,
                update: 0,
                replace: 0,
                delete: 0,
                no_op: 10,
            },
            destructive_resources: Vec::new(),
            iam_or_network_changes: Vec::new(),
            risk_floor: RiskLevel::Low,
            passed_policy: true,
        }),
        sql_lint: Some(lint_sql_migrations(&[(
            "001_idx.sql".to_string(),
            "SET LOCAL lock_timeout = '2s'; CREATE INDEX CONCURRENTLY idx_orders_user ON orders (user_id);"
                .to_string(),
        )])),
        external_signals: Vec::new(),
    }
}

#[test]
fn ai_council_passes_clean_pr_across_all_three_roles() {
    let bundle = clean_bundle();
    let clean_diff = "\
diff --git a/src/handlers.rs b/src/handlers.rs
--- a/src/handlers.rs
+++ b/src/handlers.rs
@@ -10,3 +10,4 @@
+pub fn health_tag() -> &'static str { \"ok\" }
-// removed old comment containing password = \"old_removed_secret_12345\"
";
    let review = evaluate_ai_council(&AiReviewInput {
        bundle: &bundle,
        diff_patch: Some(clean_diff),
        prior_rollback_prs: &[],
        high_risk_paths: &["services/ledger/".to_string()],
    });

    assert!(review.passed);
    assert_eq!(review.max_severity, RiskLevel::Low);
    assert!(review.findings.is_empty());
    assert_eq!(review.role_verdicts.len(), 3);
    assert_eq!(review.role_verdicts[0].role, ReviewerRole::Security);
    assert_eq!(
        review.role_verdicts[1].role,
        ReviewerRole::ReliabilityAndData
    );
    assert_eq!(review.role_verdicts[2].role, ReviewerRole::Infrastructure);
    assert_eq!(ReviewerRole::Infrastructure.label(), "Infrastructure");
    assert_eq!(ReviewerRole::Infrastructure.slug(), "infrastructure");
    assert_eq!(
        serde_json::from_str::<ReviewerRole>("\"cost_and_infra\"").expect("legacy alias"),
        ReviewerRole::Infrastructure
    );
    assert_eq!(
        serde_json::from_str::<ReviewerRole>("\"infrastructure\"").expect("canonical slug"),
        ReviewerRole::Infrastructure
    );
    assert_eq!(
        "cost_and_infra"
            .parse::<ReviewerRole>()
            .expect("legacy from_str"),
        ReviewerRole::Infrastructure
    );
    assert!(review.role_verdicts.iter().all(|rv| rv.passed));

    let md = review.render_markdown_section();
    assert!(md.contains("### AI Review Council"));
    assert!(md.contains("**Council Verdict:** `PASS`"));
    assert!(md.contains("**Security**"));
    assert!(md.contains("**Reliability & Data**"));
    assert!(md.contains("**Infrastructure**"));
}

#[test]
fn ai_council_catches_security_infrastructure_and_rollback_risks() {
    let mut bundle = clean_bundle();
    // Self-approval violation (@Makefast-Agent == makefast-agent)
    bundle.approving_actor = Some("@Makefast-Agent".to_string());

    // IAM-modifying OpenTofu plan
    let plan_json = r#"{
        "format_version": "1.2",
        "terraform_version": "1.8.0 (OpenTofu)",
        "resource_changes": [
            {
                "address": "aws_iam_role_policy.checkout_admin",
                "type": "aws_iam_role_policy",
                "change": {
                    "actions": ["update"],
                    "before": {},
                    "after": {}
                }
            },
            {
                "address": "aws_instance.gpu_worker",
                "type": "aws_instance",
                "change": {
                    "actions": ["create"],
                    "before": null,
                    "after": {
                        "instance_type": "g5.2xlarge",
                        "desired_capacity": 1
                    }
                }
            }
        ]
    }"#;
    let iac_report = score_plan_json(plan_json, None).expect("valid plan");
    assert_eq!(iac_report.risk_floor, RiskLevel::High);
    bundle.iac = Some(iac_report);

    // Browser pixel regression
    bundle.browser = Some(BrowserProofReport {
        seed: 42,
        viewport: (1280, 720),
        routes_checked: 2,
        pixel_identical_routes: 1,
        true_regressions: 1,
        flakes_quarantined: 0,
        route_proofs: vec![BrowserRouteProof {
            route: "/checkout/pay".to_string(),
            base_dom_sha256: "aa".to_string(),
            candidate_dom_sha256: "bb".to_string(),
            base_png_sha256: "cc".to_string(),
            candidate_png_sha256: "dd".to_string(),
            diff_pixels: 940,
            console_errors_added: 1,
            unmatched_network_requests: 0,
            verdict: FlakeVerdict::TrueCandidateRegression,
        }],
        passed: false,
    });

    // Diff touching high-risk path with hardcoded AWS key + wildcard IAM + oversized GPU topology
    let risky_diff = "\
diff --git a/services/checkout/auth.rs b/services/checkout/auth.rs
--- a/services/checkout/auth.rs
+++ b/services/checkout/auth.rs
@@ -1,2 +1,5 @@
+const PROD_AWS_KEY: &str = \"AKIAIOSFODNN7EXAMPLE\";
+const POLICY: &str = r#\"{\"Action\": \"*\", \"Resource\": \"*\"}\"#;
diff --git a/infra/gpu.tf b/infra/gpu.tf
--- a/infra/gpu.tf
+++ b/infra/gpu.tf
@@ -1,2 +1,3 @@
+resource \"aws_instance\" \"trainer\" { instance_type = \"p4d.24xlarge\" }
";

    let high_risk_paths = vec!["services/checkout/".to_string()];
    let prior_rollbacks = [401_u64, 419_u64];

    let review = evaluate_ai_council(&AiReviewInput {
        bundle: &bundle,
        diff_patch: Some(risky_diff),
        prior_rollback_prs: &prior_rollbacks,
        high_risk_paths: &high_risk_paths,
    });

    assert!(!review.passed);
    assert_eq!(review.max_severity, RiskLevel::Critical);

    let sec_verdict = review
        .role_verdicts
        .iter()
        .find(|r| r.role == ReviewerRole::Security)
        .expect("security verdict");
    assert!(!sec_verdict.passed);
    assert_eq!(sec_verdict.max_severity, RiskLevel::Critical);

    let rel_verdict = review
        .role_verdicts
        .iter()
        .find(|r| r.role == ReviewerRole::ReliabilityAndData)
        .expect("reliability verdict");
    assert!(!rel_verdict.passed);
    assert_eq!(rel_verdict.max_severity, RiskLevel::High);

    let infra_verdict = review
        .role_verdicts
        .iter()
        .find(|r| r.role == ReviewerRole::Infrastructure)
        .expect("infrastructure verdict");
    assert!(!infra_verdict.passed);
    assert!(infra_verdict.max_severity >= RiskLevel::High);
    assert!(review
        .findings
        .iter()
        .any(|f| f.rule_id == "MF-INFRA-002" && f.blocking));

    // Ensure rollback PR numbers and file targets appear in council findings & markdown
    assert!(review
        .findings
        .iter()
        .any(|f| f.role == ReviewerRole::ReliabilityAndData
            && f.detail.contains("#401")
            && f.detail.contains("#419")
            && f.detail.contains("services/checkout/")));

    let md = review.render_markdown_section();
    assert!(md.contains("**Council Verdict:** `FAIL`"));
    assert!(md.contains("BLOCKING"));
    assert!(md.contains("services/checkout/auth.rs"));
    assert!(md.contains("#401"));
}

#[test]
fn ai_council_merges_external_llm_findings_asymmetrically() {
    let bundle = clean_bundle();
    let base_review = evaluate_ai_council(&AiReviewInput::new(&bundle));
    assert!(base_review.passed);
    assert_eq!(base_review.max_severity, RiskLevel::Low);

    // Parse structured JSON response from an external BYOK ModelGateway security reviewer
    let llm_json = r#"{
        "findings": [
            {
                "rule_id": "LLM-SEC-AUTHZ",
                "severity": "high",
                "blocking": true,
                "title": "Missing tenant_id predicate in invoice query",
                "detail": "Cross-tenant read possible when org_override header is set",
                "file_or_resource": "src/invoices.rs"
            }
        ]
    }"#;
    let ext_findings = parse_external_role_findings_json(
        ReviewerRole::Security,
        "anthropic/claude-sonnet",
        llm_json,
    )
    .expect("parse external LLM findings");
    assert_eq!(ext_findings.len(), 1);

    let escalated = merge_external_role_findings(&base_review, &ext_findings);
    assert!(!escalated.passed);
    assert_eq!(escalated.max_severity, RiskLevel::High);

    // Attempting to merge a benign Low external finding afterwards MUST NOT downgrade High or pass!
    let benign_ext = vec![AiReviewFinding {
        role: ReviewerRole::Security,
        rule_id: "LLM-LGTM".to_string(),
        severity: RiskLevel::Low,
        blocking: false,
        title: "Formatting clean".to_string(),
        detail: "No style issues".to_string(),
        file_or_resource: None,
        source: "secondary-llm".to_string(),
    }];
    let still_blocked = merge_external_role_findings(&escalated, &benign_ext);
    assert!(!still_blocked.passed);
    assert_eq!(still_blocked.max_severity, RiskLevel::High);

    // Feeding council signal into `evaluate_gate` blocks unattended Auto merge
    let cfg = MakefastConfig::from_toml_str(
        "[project]\nname = \"checkout-api\"\n[approval]\nmode = \"auto\"\n",
    )
    .expect("valid config");
    let mut gated_bundle = bundle;
    gated_bundle
        .external_signals
        .push(still_blocked.to_external_check_signal());
    let decision = evaluate_gate(&cfg, &gated_bundle);
    assert!(!decision.checks_passed);
    assert_eq!(decision.computed_risk, RiskLevel::High);
    assert_eq!(decision.action, GateAction::BlockedFailedChecks);
}

#[test]
fn signed_changelog_entry_verifies_and_detects_any_field_tampering() {
    let signer = ReceiptSigner::from_seed_hex(
        "1112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f30",
    )
    .expect("valid seed");
    let wrong_signer = ReceiptSigner::generate();

    let entry = sign_changelog_entry(
        &signer,
        ChangeLogRecordInput {
            repo: "acme/checkout-api".to_string(),
            pr_number: Some(88),
            commit_sha: "2222bbbb".to_string(),
            what_changed: "Added composite index idx_orders_user with lock_timeout=2s".to_string(),
            why_changed: "Eliminate p99 latency spike observed in incident inc-204".to_string(),
            checks_ran: vec![
                "tri_fork_replay".to_string(),
                "deterministic_browser".to_string(),
                "iac_blast_radius".to_string(),
                "sql_migration_lint".to_string(),
                "ai_review_council".to_string(),
            ],
            ai_council_passed: true,
            approved_by: "principal-eng".to_string(),
            approval_source: "slack".to_string(),
            gate_action: GateAction::AutoMergeAllowed,
            receipt_id: Some("rcpt-9988776655443322".to_string()),
        },
    )
    .expect("sign changelog entry");

    assert!(entry.entry_id.starts_with("chg-"));
    assert!(verify_changelog_entry(&entry, &signer.public_key_hex()).expect("verify ok"));

    // Wrong key -> Ok(false)
    assert!(
        !verify_changelog_entry(&entry, &wrong_signer.public_key_hex())
            .expect("wrong key returns false")
    );

    // Tamper `approved_by` -> Ok(false)
    let mut t_approver = entry.clone();
    t_approver.approved_by = "attacker".to_string();
    assert!(!verify_changelog_entry(&t_approver, &signer.public_key_hex()).unwrap());

    // Tamper `what_changed` (even if attacker recomputes `payload_sha256`!) -> Ok(false)
    let mut t_what = entry.clone();
    t_what.what_changed = "Dropped audit table".to_string();
    assert!(!verify_changelog_entry(&t_what, &signer.public_key_hex()).unwrap());

    // Tamper `ai_council_passed` -> Ok(false)
    let mut t_council = entry.clone();
    t_council.ai_council_passed = false;
    assert!(!verify_changelog_entry(&t_council, &signer.public_key_hex()).unwrap());

    // Tamper `gate_action` -> Ok(false)
    let mut t_action = entry.clone();
    t_action.gate_action = GateAction::ShadowReportOnly;
    assert!(!verify_changelog_entry(&t_action, &signer.public_key_hex()).unwrap());

    // Tamper `checks_ran` -> Ok(false)
    let mut t_checks = entry.clone();
    t_checks.checks_ran.push("fake_check".to_string());
    assert!(!verify_changelog_entry(&t_checks, &signer.public_key_hex()).unwrap());

    // Tamper `pr_number` -> Ok(false)
    let mut t_pr = entry.clone();
    t_pr.pr_number = Some(999);
    assert!(!verify_changelog_entry(&t_pr, &signer.public_key_hex()).unwrap());

    // Tamper `signature_hex` (valid hex, zeroed bytes) -> Ok(false)
    let mut t_sig = entry.clone();
    t_sig.signature_hex = "00".repeat(64);
    assert!(!verify_changelog_entry(&t_sig, &signer.public_key_hex()).unwrap());

    // Malformed hex -> Err
    assert!(verify_changelog_entry(&entry, "not-valid-hex").is_err());
    let mut bad_sig_hex = entry;
    bad_sig_hex.signature_hex = "zzzz".to_string();
    assert!(verify_changelog_entry(&bad_sig_hex, &signer.public_key_hex()).is_err());
}

#[test]
fn ai_council_catches_5xx_db_lock_sql_lint_and_stateful_infra_deletes() {
    let mut bundle = clean_bundle();
    bundle.tri_fork = Some(TriForkProofReport {
        total_exchanges: 40,
        identical_count: 35,
        auto_masked_noise_paths: Vec::new(),
        deltas: Vec::new(),
        breaking_deltas: 2,
        base_5xx_count: 0,
        candidate_5xx_count: 3,
        base_sql_queries: 40,
        candidate_sql_queries: 120,
        db_lock_proof: Some(DbLockProof {
            migration_files_applied: 1,
            max_access_exclusive_ms: 1_800,
            max_allowed_lock_ms: 250,
            blocked_queries_observed: 9,
            passed: false,
        }),
        passed: false,
    });
    bundle.sql_lint = Some(lint_sql_migrations(&[(
        "002_drop.sql".to_string(),
        "DROP TABLE customer_ledgers;".to_string(),
    )]));
    bundle.iac = Some(
        score_plan_json(
            r#"{
                "terraform_version": "1.8.0",
                "resource_changes": [{
                    "address": "aws_db_instance.primary",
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

    let review = evaluate_ai_council(&AiReviewInput::new(&bundle));
    assert!(!review.passed);
    assert_eq!(review.max_severity, RiskLevel::Critical);
    assert!(review
        .findings
        .iter()
        .any(|f| f.rule_id == "MF-REL-001" && f.blocking));
    assert!(review
        .findings
        .iter()
        .any(|f| f.rule_id == "MF-REL-003" && f.blocking));
    assert!(review
        .findings
        .iter()
        .any(|f| f.rule_id == "MF-REL-005" && f.blocking));
    assert!(review
        .findings
        .iter()
        .any(|f| f.rule_id == "MF-INFRA-001" && f.blocking));
}
