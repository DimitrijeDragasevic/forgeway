//! End-to-end integration tests exercising the public root API of `mf-gate`.

use mf_gate::{
    evaluate_gate, lint_sql_migrations, score_plan_json, sign_receipt, verify_receipt,
    ReceiptSigner,
};
use mf_protocol::{ExternalCheckSignal, GateAction, MakefastConfig, ProofBundleInput, RiskLevel};

#[test]
fn full_gate_pipeline_scores_iac_sql_verdict_and_dsse_receipt() {
    let config = MakefastConfig::from_toml_str(
        r#"
[project]
name = "ledger-service"
cloud = "aws"

[approval]
mode = "auto"
require_distinct_approver = true
"#,
    )
    .expect("valid config");

    let plan_json = r#"{
        "format_version": "1.2",
        "terraform_version": "1.8.2",
        "resource_changes": [
            {
                "address": "aws_security_group.api_ingress",
                "type": "aws_security_group",
                "change": {
                    "actions": ["update"],
                    "before": {},
                    "after": {}
                }
            },
            {
                "address": "aws_instance.api",
                "type": "aws_instance",
                "change": {
                    "actions": ["update"],
                    "before": { "instance_type": "t3.medium" },
                    "after": { "instance_type": "t3.large" }
                }
            }
        ]
    }"#;

    let iac_report = score_plan_json(plan_json, None).expect("score plan");
    assert_eq!(iac_report.engine, "terraform");
    assert_eq!(iac_report.risk_floor, RiskLevel::High);
    assert!(iac_report.passed_policy);

    let sql_report = lint_sql_migrations(&[(
        "20261127_add_ledger_idx.sql".to_string(),
        "SET LOCAL lock_timeout = '2s';\nCREATE INDEX CONCURRENTLY idx_ledger_acct ON ledger_entries (account_id);".to_string(),
    )]);
    assert!(sql_report.passed);
    assert_eq!(sql_report.risk_floor, RiskLevel::Low);

    let mut bundle = ProofBundleInput {
        repo: "acme/ledger-service".to_string(),
        pr_number: Some(512),
        base_commit: "abc1234".to_string(),
        candidate_commit: "def5678".to_string(),
        change_category: Some("infrastructure".to_string()),
        environment: Some("staging".to_string()),
        triggering_actor: "agent-bot".to_string(),
        approving_actor: None,
        tri_fork: None,
        browser: None,
        iac: Some(iac_report),
        sql_lint: Some(sql_report),
        external_signals: vec![ExternalCheckSignal {
            source: "ci-lint".to_string(),
            passed: true,
            raised_risk: Some(RiskLevel::Low),
            summary: "CI green".to_string(),
        }],
    };

    // High risk from security group update cannot be downgraded by Low external signal,
    // so unattended Auto mode escalates to AwaitHumanApproval.
    let initial_decision = evaluate_gate(&config, &bundle);
    assert_eq!(initial_decision.computed_risk, RiskLevel::High);
    assert!(initial_decision.checks_passed);
    assert_eq!(initial_decision.action, GateAction::AwaitHumanApproval);

    // Distinct human approver unlocks merge.
    bundle.approving_actor = Some("staff-sre".to_string());
    let approved_decision = evaluate_gate(&config, &bundle);
    assert_eq!(approved_decision.action, GateAction::AutoMergeAllowed);
    assert!(approved_decision.distinct_approver_satisfied);

    // Sign and verify DSSE in-toto receipt.
    let signer = ReceiptSigner::generate();
    let receipt = sign_receipt(&signer, &bundle, approved_decision).expect("sign");
    assert!(verify_receipt(&receipt, &signer.public_key_hex()).expect("verify"));
}
