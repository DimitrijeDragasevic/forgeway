use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use chrono::Utc;
use mf_gate::{
    evaluate_ai_council, evaluate_ai_council_live, evaluate_gate, evaluate_migration_governance,
    lint_sql_migrations, score_plan_json, sign_aws_sigv4_bedrock, sign_changelog_entry,
    sign_changelog_entry_chained, sign_receipt, verify_changelog_chain, verify_receipt,
    AiCouncilLlmConfig, AiCouncilProviderKind, AiReviewInput, ChangeLogRecordInput,
    GhostExecutionPlan, ReceiptSigner,
};
use mf_protocol::{ExternalCheckSignal, GateAction, MakefastConfig, ProofBundleInput, RiskLevel};
use proptest::prelude::*;
use serde_json::json;

#[test]
fn sec_c10_empty_proof_bundle_fails_closed() {
    let mut cfg = MakefastConfig::named("sec-gate");
    cfg.approval.mode = mf_protocol::ApprovalMode::Auto;
    let empty_bundle = ProofBundleInput {
        repo: "acme/core".to_string(),
        pr_number: Some(12),
        base_commit: "aaa111".to_string(),
        candidate_commit: "bbb222".to_string(),
        change_category: None,
        environment: None,
        triggering_actor: "dev".to_string(),
        approving_actor: Some("reviewer".to_string()),
        tri_fork: None,
        browser: None,
        iac: None,
        sql_lint: None,
        external_signals: Vec::new(),
    };
    let decision = evaluate_gate(&cfg, &empty_bundle);
    assert!(!decision.checks_passed, "empty bundle must fail closed");
    assert_ne!(decision.action, GateAction::AutoMergeAllowed);
}

#[test]
fn new_13_iac_ignores_non_finite_attributes_and_covers_expanded_resources() {
    // 1. Arbitrary non-finite string attributes inside resource blocks must never break
    //    plan parsing or corrupt blast-radius action counting / risk floor resolution.
    for attr_val in ["NaN", "inf", "-inf"] {
        let create_plan = json!({
            "resource_changes": [{
                "address": "aws_instance.huge",
                "type": "aws_instance",
                "change": {
                    "actions": ["create"],
                    "after": {
                        "instance_type": "m5.24xlarge",
                        "custom_metric": attr_val
                    }
                }
            }]
        });
        let create_rep = score_plan_json(&create_plan.to_string(), None).expect("score plan");
        assert_eq!(create_rep.actions.create, 1);
        assert_eq!(create_rep.risk_floor, RiskLevel::Low);
        assert!(create_rep.passed_policy);

        let update_plan = json!({
            "resource_changes": [{
                "address": "aws_instance.huge",
                "type": "aws_instance",
                "change": {
                    "actions": ["update"],
                    "before": { "instance_type": "m5.large" },
                    "after": {
                        "instance_type": "m5.24xlarge",
                        "custom_metric": attr_val
                    }
                }
            }]
        });
        let update_rep =
            score_plan_json(&update_plan.to_string(), None).expect("score update plan");
        assert_eq!(update_rep.actions.update, 1);
        assert_eq!(update_rep.risk_floor, RiskLevel::Medium);
        assert!(update_rep.passed_policy);
    }

    // 2. Expanded IAM/network + stateful resources + deletion_protection on delete + forget action
    let plan = json!({
        "resource_changes": [
            {
                "address": "aws_s3_bucket_policy.public",
                "type": "aws_s3_bucket_policy",
                "change": { "actions": ["update"], "before": {}, "after": {} }
            },
            {
                "address": "aws_kms_key.primary",
                "type": "aws_kms_key",
                "change": {
                    "actions": ["delete"],
                    "before": { "deletion_protection": true },
                    "after": null
                }
            },
            {
                "address": "aws_ebs_volume.data",
                "type": "aws_ebs_volume",
                "change": { "actions": ["delete"], "before": {}, "after": null }
            },
            {
                "address": "kubernetes_cluster_role_binding_v1.admin",
                "type": "kubernetes_cluster_role_binding_v1",
                "change": { "actions": ["create"], "after": {} }
            },
            {
                "address": "aws_rds_cluster.forgotten",
                "type": "aws_rds_cluster",
                "change": { "actions": ["forget"], "before": {}, "after": null }
            }
        ]
    });

    let report = score_plan_json(&plan.to_string(), None).expect("score expanded plan");
    assert_eq!(report.risk_floor, RiskLevel::Critical);
    assert!(report
        .iam_or_network_changes
        .iter()
        .any(|r| r.contains("aws_s3_bucket_policy")));
    assert!(report
        .iam_or_network_changes
        .iter()
        .any(|r| r.contains("kubernetes_cluster_role_binding_v1")));
    assert!(report
        .destructive_resources
        .iter()
        .any(|r| r.contains("aws_ebs_volume")));
    assert!(report
        .destructive_resources
        .iter()
        .any(|r| r.contains("aws_rds_cluster.forgotten")));
    assert!(
        report
            .destructive_resources
            .iter()
            .any(|r| r.contains("aws_kms_key.primary")),
        "deletion_protection on `before` during delete must be flagged"
    );
}

#[test]
fn h8_and_new14_sql_lint_blocks_dangerous_ddl_and_unbounded_lock_timeout() {
    let dangerous_cases = [
        ("DO $$ BEGIN EXECUTE 'DROP TABLE users'; END $$;", "DO $$"),
        ("DROP SCHEMA billing CASCADE;", "DROP SCHEMA"),
        ("DROP DATABASE prod;", "DROP DATABASE"),
        ("VACUUM FULL orders;", "VACUUM FULL"),
        ("CLUSTER orders USING idx_orders;", "CLUSTER"),
        ("REINDEX TABLE orders;", "REINDEX"),
        ("LOCK TABLE orders IN ACCESS EXCLUSIVE MODE;", "LOCK TABLE"),
        (
            "ALTER TABLE users ALTER COLUMN email SET NOT NULL;",
            "SET NOT NULL",
        ),
        (
            "ALTER TABLE users RENAME COLUMN name TO full_name;",
            "RENAME",
        ),
        (
            "ALTER TABLE users ADD CONSTRAINT chk_age CHECK (age > 0);",
            "CHECK",
        ),
        ("TRUNCATE TABLE audit_logs;", "TRUNCATE"),
        (
            "ALTER TABLE users MODIFY COLUMN email VARCHAR(512);",
            "MODIFY",
        ),
        (
            "ALTER TABLE users CHANGE COLUMN name full_name VARCHAR(255);",
            "CHANGE",
        ),
        ("RENAME TABLE users TO users_old;", "RENAME TABLE"),
    ];

    for (sql, label) in dangerous_cases {
        let report = lint_sql_migrations(&[("001_test.sql".to_string(), sql.to_string())]);
        assert!(
            !report.passed,
            "SQL lint must fail on dangerous DDL ({label}): {sql} -> {report:?}"
        );
    }

    // Invalid / zero / excessive lock_timeout values MUST NOT satisfy lock_timeout check
    for bad_timeout in [
        "SET lock_timeout = '0 ms'; ALTER TABLE t ADD COLUMN c INT;",
        "SET lock_timeout = '0min'; ALTER TABLE t ADD COLUMN c INT;",
        "SET lock_timeout = '999999s'; ALTER TABLE t ADD COLUMN c INT;",
        "SET lock_timeout = '10s'; ALTER TABLE t ADD COLUMN c INT;",
    ] {
        let report = lint_sql_migrations(&[("001_lt.sql".to_string(), bad_timeout.to_string())]);
        assert!(
            report.findings.iter().any(|f| f.rule_id == "MF-SQL-005"),
            "unsafe lock_timeout must trigger MF-SQL-005: {bad_timeout} -> {report:?}"
        );
    }

    let safe_timeout = lint_sql_migrations(&[(
        "001_safe.sql".to_string(),
        "SET lock_timeout = '2s'; ALTER TABLE users ADD COLUMN nickname TEXT;".to_string(),
    )]);
    assert!(
        !safe_timeout
            .findings
            .iter()
            .any(|f| f.rule_id == "MF-SQL-005"),
        "bounded 2s lock_timeout must pass MF-SQL-005"
    );
    assert!(safe_timeout.passed);

    // Governance planner flags dangerous MySQL/PG ops too
    let gov = evaluate_migration_governance(&[(
        "002_mysql.sql".to_string(),
        "ALTER TABLE users MODIFY COLUMN email VARCHAR(512);".to_string(),
    )]);
    assert!(!gov.passed);
}

proptest! {
    #[test]
    fn prop_ghost_command_line_safely_single_quotes_untrusted_inputs(
        host in "[a-zA-Z0-9._$`;|&'() \\n-]{1,24}",
        db in "[a-zA-Z0-9._$`;|&'() -]{1,24}",
        table in "[a-zA-Z0-9._$`;|&'() -]{1,24}",
        alter in "[a-zA-Z0-9 _(),;$`'|&]{1,40}",
    ) {
        let plan = GhostExecutionPlan {
            binary: "gh-ost".to_string(),
            host: host.clone(),
            database: db.clone(),
            table: table.clone(),
            alter_clause: alter.clone(),
            max_load_threads_running: 50,
            critical_load_threads_running: 100,
            chunk_size: 1000,
            cut_over: "atomic".to_string(),
            initially_drop_old_table: false,
            args: vec![
                format!("--host={host}"),
                format!("--database={db}"),
                format!("--table={table}"),
                format!("--alter={alter}"),
            ],
        };
        let cmd = plan.command_line();
        // Verify unquoted command substitution or shell chaining never leaks outside single quotes
        let mut in_single_quote = false;
        let mut chars = cmd.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\'' {
                in_single_quote = !in_single_quote;
            } else if !in_single_quote {
                if ch == '\\' && chars.peek() == Some(&'\'') {
                    // Escaped single quote `\'` inside POSIX `'\''` sequence
                    let _ = chars.next();
                    continue;
                }
                prop_assert!(
                    !matches!(ch, '$' | '`' | ';' | '|' | '&' | '(' | ')' | '\n'),
                    "unquoted shell metacharacter `{ch}` leaked in: {cmd}"
                );
            }
        }
        prop_assert!(!in_single_quote, "unbalanced single quotes in: {cmd}");
    }
}

#[tokio::test]
async fn new_09_and_m1_ai_review_enforces_https_sigv4_markdown_escape_and_static_rules() {
    let bundle = ProofBundleInput {
        repo: "acme/app".to_string(),
        pr_number: Some(9),
        base_commit: "main".to_string(),
        candidate_commit: "abc123".to_string(),
        change_category: None,
        environment: None,
        triggering_actor: "dev".to_string(),
        approving_actor: Some("rev".to_string()),
        tri_fork: None,
        browser: None,
        iac: None,
        sql_lint: None,
        external_signals: vec![ExternalCheckSignal {
            source: "ci".to_string(),
            passed: true,
            raised_risk: Some(RiskLevel::Low),
            summary: "ok".to_string(),
        }],
    };

    // 1. Non-loopback http:// endpoint rejected & API key scrubbed from error
    let llm_cfg = AiCouncilLlmConfig::new(
        "http://llm.external.example.com/v1/chat/completions",
        "sk-secret-key-999",
        "gpt-4o",
        AiCouncilProviderKind::OpenAiCompatible,
    );
    let input =
        AiReviewInput::new(&bundle).with_diff_patch("diff --git a/a.rs b/a.rs\n+let x = 1;");
    let err = evaluate_ai_council_live(&input, &llm_cfg)
        .await
        .expect_err("non-loopback http endpoint must be rejected");
    assert!(
        !err.to_string().contains("sk-secret-key-999"),
        "API key must be scrubbed from error messages"
    );

    // 2. AWS SigV4 Bedrock signing produces valid AWS4-HMAC-SHA256 authorization headers
    let sigv4 = sign_aws_sigv4_bedrock(
        "POST",
        "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet/converse",
        "us-east-1",
        "AKIAIOSFODNN7EXAMPLE",
        "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        Some("session-tok-123"),
        "application/json",
        "security",
        br#"{"messages":[]}"#,
        chrono::DateTime::parse_from_rfc3339("2026-12-07T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc),
    )
    .expect("sigv4 sign");
    assert!(sigv4.authorization.starts_with(
        "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20261207/us-east-1/bedrock/aws4_request,"
    ));
    assert!(sigv4.authorization.contains("x-amz-security-token"));
    assert_eq!(sigv4.amz_date, "20261207T120000Z");
    assert_eq!(sigv4.security_token.as_deref(), Some("session-tok-123"));
    assert_eq!(sigv4.payload_sha256.len(), 64);

    // 3. Static rules MF-SEC-004 (::/0 + multiline) & MF-SEC-005 (unsafe{ / unsafe impl)
    let diff = "\
diff --git a/net.tf b/net.tf
+resource \"aws_security_group_rule\" \"v6\" {
+  cidr_blocks = [
+    \"::/0\"
+  ]
+}
diff --git a/src/lib.rs b/src/lib.rs
+unsafe{ core::ptr::null::<u8>().read(); }
+unsafe impl Send for Foo {}
";
    let review = evaluate_ai_council(&AiReviewInput::new(&bundle).with_diff_patch(diff));
    assert!(
        review.findings.iter().any(|f| f.rule_id == "MF-SEC-004"),
        "expected MF-SEC-004 for ::/0 multi-line CIDR: {:?}",
        review.findings
    );
    assert!(
        review.findings.iter().any(|f| f.rule_id == "MF-SEC-005"),
        "expected MF-SEC-005 for `unsafe{{` / `unsafe impl`: {:?}",
        review.findings
    );

    // 4. Markdown escaping on LLM-returned fields
    let mut injected = review.clone();
    if let Some(first) = injected.role_verdicts.first_mut() {
        first.summary = "Summary\n[click](https://evil.test)<script>alert(1)</script>".to_string();
    }
    let md = injected.render_markdown_section();
    assert!(!md.contains("<script>"));
    assert!(!md.contains("[click](https://evil.test)"));
}

#[test]
fn sec_c10_dsse_predicate_subject_cross_check_and_changelog_chain() {
    let signer = ReceiptSigner::generate();
    let bundle = ProofBundleInput {
        repo: "acme/ledger".to_string(),
        pr_number: Some(42),
        base_commit: "base123".to_string(),
        candidate_commit: "cand456".to_string(),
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
    let decision = evaluate_gate(&MakefastConfig::named("ledger"), &bundle);
    let receipt = sign_receipt(&signer, &bundle, decision).expect("sign receipt");
    assert!(verify_receipt(&receipt, &signer.public_key_hex()).unwrap());

    // Tampering subject name while keeping valid signature on tampered DSSE fails verification
    let mut statement: serde_json::Value = serde_json::from_slice(
        &BASE64_STANDARD
            .decode(&receipt.envelope.payload_base64)
            .unwrap(),
    )
    .unwrap();
    statement["subject"][0]["name"] = json!("evil/other-repo");
    let tampered_bytes = serde_json::to_vec(&statement).unwrap();
    let mut forged = receipt.clone();
    forged.envelope.payload_base64 = BASE64_STANDARD.encode(&tampered_bytes);
    forged.statement_sha256 = mf_protocol::sha256_hex(&tampered_bytes);
    assert!(!verify_receipt(&forged, &signer.public_key_hex()).unwrap());

    // Hash-chained changelog entries detect deletion / mutation
    let mk_input = |commit: &str| ChangeLogRecordInput {
        repo: "acme/ledger".to_string(),
        pr_number: Some(42),
        commit_sha: commit.to_string(),
        what_changed: format!("Change {commit}"),
        why_changed: "Verified".to_string(),
        checks_ran: vec!["ci-tests".to_string()],
        ai_council_passed: true,
        approved_by: "bob".to_string(),
        approval_source: "github".to_string(),
        gate_action: GateAction::AutoMergeAllowed,
        receipt_id: Some(receipt.receipt_id.clone()),
    };
    let e1 = sign_changelog_entry(&signer, mk_input("c1")).unwrap();
    let e2 =
        sign_changelog_entry_chained(&signer, mk_input("c2"), Some(&e1.payload_sha256)).unwrap();
    let e3 =
        sign_changelog_entry_chained(&signer, mk_input("c3"), Some(&e2.payload_sha256)).unwrap();
    assert!(verify_changelog_chain(
        &[e1.clone(), e2.clone(), e3.clone()],
        &signer.public_key_hex()
    )
    .unwrap());
    // Dropping e2 breaks the hash chain!
    assert!(!verify_changelog_chain(&[e1, e3], &signer.public_key_hex()).unwrap());
}
