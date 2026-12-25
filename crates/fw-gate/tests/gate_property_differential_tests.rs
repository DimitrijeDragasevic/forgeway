use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use fw_gate::{
    evaluate_gate, evaluate_gate_with_primary_proof, evaluate_migration_governance,
    lint_sql_migrations, sign_changelog_entry, sign_receipt, verify_changelog_entry,
    verify_receipt, ChangeLogRecordInput, ReceiptSigner,
};
use fw_protocol::{
    ApprovalMode, ExternalCheckSignal, ForgewayConfig, GateAction, GateDecision,
    IacBlastRadiusReport, ProofBundleInput, ResourceActionCounts, RiskLevel,
};
use proptest::prelude::*;

fn arb_approval_mode() -> impl Strategy<Value = ApprovalMode> {
    prop_oneof![
        Just(ApprovalMode::Shadow),
        Just(ApprovalMode::Ask),
        Just(ApprovalMode::Auto),
        Just(ApprovalMode::Propose),
    ]
}

fn arb_risk_level() -> impl Strategy<Value = RiskLevel> {
    prop_oneof![
        Just(RiskLevel::Low),
        Just(RiskLevel::Medium),
        Just(RiskLevel::High),
        Just(RiskLevel::Critical),
    ]
}

fn arb_actor() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9_-]{1,15}".prop_map(|s| s)
}

fn arb_sql_ident() -> impl Strategy<Value = String> {
    // Avoid SQL keywords by prefixing with a fixed identifier prefix.
    "[a-z][a-z0-9_]{1,12}".prop_map(|s| format!("fw_{s}"))
}

fn arb_sql_type() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("TEXT".to_string()),
        Just("INTEGER".to_string()),
        Just("BIGINT".to_string()),
        Just("BOOLEAN".to_string()),
        Just("VARCHAR(64)".to_string()),
    ]
}

fn arb_sql_constant_default() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("'active'".to_string()),
        Just("'US'".to_string()),
        Just("0".to_string()),
        Just("-1".to_string()),
        Just("true".to_string()),
        Just("false".to_string()),
    ]
}

fn config_with_approval(mode: ApprovalMode, require_distinct_approver: bool) -> ForgewayConfig {
    let mut cfg = ForgewayConfig::named("gate-prop-service");
    cfg.approval.mode = mode;
    cfg.approval.require_distinct_approver = require_distinct_approver;
    cfg
}

fn bundle_with(
    risk: RiskLevel,
    checks_passed: bool,
    triggering_actor: String,
    approving_actor: Option<String>,
) -> ProofBundleInput {
    ProofBundleInput {
        repo: "acme/payments".to_string(),
        pr_number: Some(42),
        base_commit: "1111111111111111111111111111111111111111".to_string(),
        candidate_commit: "2222222222222222222222222222222222222222".to_string(),
        change_category: None,
        environment: None,
        triggering_actor,
        approving_actor,
        tri_fork: None,
        browser: None,
        iac: Some(IacBlastRadiusReport {
            engine: "opentofu".to_string(),
            actions: ResourceActionCounts::default(),
            destructive_resources: if checks_passed {
                Vec::new()
            } else {
                vec!["aws_rds_cluster.main".to_string()]
            },
            iam_or_network_changes: Vec::new(),
            risk_floor: risk,
            passed_policy: checks_passed,
        }),
        sql_lint: None,
        external_signals: Vec::new(),
    }
}

/// Independent reference decision-table oracle for `evaluate_gate`.
fn reference_gate_oracle(
    mode: ApprovalMode,
    risk: RiskLevel,
    checks_passed: bool,
    require_distinct_approver: bool,
    triggering_actor: &str,
    approving_actor: Option<&str>,
) -> (bool, GateAction) {
    let trig_norm = triggering_actor
        .trim()
        .trim_start_matches('@')
        .to_ascii_lowercase();

    let distinct_ok = match approving_actor {
        None => false,
        Some(raw) => {
            let appr_norm = raw.trim().trim_start_matches('@').to_ascii_lowercase();
            if appr_norm.is_empty() {
                false
            } else if require_distinct_approver {
                !trig_norm.is_empty() && appr_norm != trig_norm
            } else {
                true
            }
        }
    };

    let action = match mode {
        ApprovalMode::Shadow => GateAction::ShadowReportOnly,
        ApprovalMode::Propose => {
            if checks_passed {
                GateAction::ProposeOnly
            } else {
                GateAction::BlockedFailedChecks
            }
        }
        ApprovalMode::Ask => {
            if !checks_passed {
                GateAction::BlockedFailedChecks
            } else if approving_actor.is_some() && !distinct_ok {
                GateAction::BlockedSelfApproval
            } else if distinct_ok {
                GateAction::AutoMergeAllowed
            } else {
                GateAction::AwaitHumanApproval
            }
        }
        ApprovalMode::Auto => {
            if !checks_passed {
                GateAction::BlockedFailedChecks
            } else if approving_actor.is_some() && !distinct_ok {
                GateAction::BlockedSelfApproval
            } else if risk == RiskLevel::Low || distinct_ok {
                GateAction::AutoMergeAllowed
            } else {
                GateAction::AwaitHumanApproval
            }
        }
    };

    (distinct_ok, action)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    // -----------------------------------------------------------------------
    // 1. Approval Decision Engine Properties
    // -----------------------------------------------------------------------

    #[test]
    fn prop_failed_checks_always_block_merge(
        mode in arb_approval_mode(),
        risk in arb_risk_level(),
        require_distinct in any::<bool>(),
        triggering in arb_actor(),
        approving in proptest::option::of(arb_actor()),
    ) {
        let cfg = config_with_approval(mode, require_distinct);
        let bundle = bundle_with(risk, false, triggering, approving);
        let decision = evaluate_gate(&cfg, &bundle);

        prop_assert!(!decision.checks_passed);
        prop_assert_ne!(decision.action, GateAction::AutoMergeAllowed);
        if mode == ApprovalMode::Shadow {
            prop_assert_eq!(decision.action, GateAction::ShadowReportOnly);
        } else {
            prop_assert_eq!(decision.action, GateAction::BlockedFailedChecks);
        }
    }

    #[test]
    fn prop_self_approval_never_permits_merge(
        mode in arb_approval_mode(),
        risk in arb_risk_level(),
        checks_passed in any::<bool>(),
        actor in arb_actor(),
        prefix_at in any::<bool>(),
        uppercase in any::<bool>(),
    ) {
        let cfg = config_with_approval(mode, true);
        let approver_variant = {
            let base = if uppercase { actor.to_ascii_uppercase() } else { actor.clone() };
            if prefix_at { format!("@{base}") } else { base }
        };
        let bundle = bundle_with(risk, checks_passed, actor, Some(approver_variant));
        let decision = evaluate_gate(&cfg, &bundle);

        prop_assert!(!decision.distinct_approver_satisfied);
        prop_assert_ne!(decision.action, GateAction::AutoMergeAllowed);
        if checks_passed && matches!(mode, ApprovalMode::Ask | ApprovalMode::Auto) {
            prop_assert_eq!(decision.action, GateAction::BlockedSelfApproval);
        }
    }

    #[test]
    fn prop_propose_mode_never_merges_or_awaits_merge(
        risk in arb_risk_level(),
        checks_passed in any::<bool>(),
        require_distinct in any::<bool>(),
        triggering in arb_actor(),
        approving in proptest::option::of(arb_actor()),
    ) {
        let cfg = config_with_approval(ApprovalMode::Propose, require_distinct);
        let bundle = bundle_with(risk, checks_passed, triggering, approving);
        let decision = evaluate_gate(&cfg, &bundle);

        prop_assert_ne!(decision.action, GateAction::AutoMergeAllowed);
        prop_assert_ne!(decision.action, GateAction::AwaitHumanApproval);
        if checks_passed {
            prop_assert_eq!(decision.action, GateAction::ProposeOnly);
        } else {
            prop_assert_eq!(decision.action, GateAction::BlockedFailedChecks);
        }
    }

    #[test]
    fn prop_auto_low_risk_passing_checks_allows_auto_merge(
        require_distinct in any::<bool>(),
        triggering in arb_actor(),
        distinct_approver in proptest::option::of(arb_actor()),
    ) {
        // Exclude explicit self-approval since SOC 2 separation-of-duties blocks self-approval.
        let approver = distinct_approver.filter(|a| !a.eq_ignore_ascii_case(&triggering));
        let cfg = config_with_approval(ApprovalMode::Auto, require_distinct);
        let bundle = bundle_with(RiskLevel::Low, true, triggering, approver);
        let decision = evaluate_gate(&cfg, &bundle);

        prop_assert_eq!(decision.computed_risk, RiskLevel::Low);
        prop_assert!(decision.checks_passed);
        prop_assert_eq!(decision.action, GateAction::AutoMergeAllowed);
    }

    #[test]
    fn prop_external_signals_are_strictly_asymmetric(
        base_risk in arb_risk_level(),
        ext_risk in arb_risk_level(),
        ext_passed in any::<bool>(),
    ) {
        let cfg = config_with_approval(ApprovalMode::Auto, true);
        let mut bundle = bundle_with(base_risk, true, "agent-1".to_string(), None);
        bundle.external_signals.push(ExternalCheckSignal {
            source: "scanner".to_string(),
            passed: ext_passed,
            raised_risk: Some(ext_risk),
            summary: "external check".to_string(),
        });

        let decision = evaluate_gate(&cfg, &bundle);
        prop_assert_eq!(decision.computed_risk, base_risk.max(ext_risk));
        prop_assert_eq!(decision.checks_passed, ext_passed);
    }

    // -----------------------------------------------------------------------
    // 2. Ed25519 DSSE Receipt & Signed Change Log Tamper Resistance
    // -----------------------------------------------------------------------

    #[test]
    fn prop_dsse_receipt_tamper_resistance(
        seed in any::<[u8; 32]>(),
        other_seed in any::<[u8; 32]>(),
        repo_suffix in arb_actor(),
        commit_a in "[0-9a-f]{40}",
        commit_b in "[0-9a-f]{40}",
        payload_flip_idx in any::<usize>(),
        sig_flip_idx in any::<usize>(),
        keyid_flip_idx in any::<usize>(),
        flip_mask in 1u8..=255u8,
    ) {
        prop_assume!(seed != other_seed);

        let signer = ReceiptSigner::from_seed_bytes(seed);
        let other = ReceiptSigner::from_seed_bytes(other_seed);
        let input = ProofBundleInput {
            repo: format!("acme/{repo_suffix}"),
            pr_number: Some(7),
            base_commit: commit_a,
            candidate_commit: commit_b,
            change_category: Some("backend".to_string()),
            environment: Some("production".to_string()),
            triggering_actor: "agent".to_string(),
            approving_actor: Some("reviewer".to_string()),
            tri_fork: None,
            browser: None,
            iac: None,
            sql_lint: None,
            external_signals: Vec::new(),
        };
        let decision = GateDecision {
            effective_mode: ApprovalMode::Ask,
            computed_risk: RiskLevel::Low,
            checks_passed: true,
            distinct_approver_satisfied: true,
            action: GateAction::AutoMergeAllowed,
            reasons: vec!["verified".to_string()],
        };

        let receipt = sign_receipt(&signer, &input, decision).expect("sign receipt");
        let pk_hex = signer.public_key_hex();

        // Genuine receipt verifies cleanly under signer key and fails under any other key.
        prop_assert!(verify_receipt(&receipt, &pk_hex).expect("verify genuine"));
        prop_assert!(!verify_receipt(&receipt, &other.public_key_hex()).expect("verify other key"));

        // 1. Mutate any byte in decoded payload -> MUST fail verification.
        let mut payload_bytes = BASE64_STANDARD
            .decode(&receipt.envelope.payload_base64)
            .expect("decode payload");
        let p_idx = payload_flip_idx % payload_bytes.len();
        payload_bytes[p_idx] ^= flip_mask;
        let mut tampered_payload = receipt.clone();
        tampered_payload.envelope.payload_base64 = BASE64_STANDARD.encode(&payload_bytes);
        prop_assert!(!verify_receipt(&tampered_payload, &pk_hex).expect("tampered payload"));

        // 2. Mutate any byte in decoded signature -> MUST fail verification.
        let mut sig_bytes = BASE64_STANDARD
            .decode(&receipt.envelope.signatures[0].sig_base64)
            .expect("decode sig");
        let s_idx = sig_flip_idx % sig_bytes.len();
        sig_bytes[s_idx] ^= flip_mask;
        let mut tampered_sig = receipt.clone();
        tampered_sig.envelope.signatures[0].sig_base64 = BASE64_STANDARD.encode(&sig_bytes);
        prop_assert!(!verify_receipt(&tampered_sig, &pk_hex).expect("tampered sig"));

        // 3. Mutate any ASCII byte in keyid -> MUST fail verification.
        let mut tampered_keyid = receipt.clone();
        let mut keyid_bytes = tampered_keyid.envelope.signatures[0].keyid.clone().into_bytes();
        let k_idx = keyid_flip_idx % keyid_bytes.len();
        keyid_bytes[k_idx] = if keyid_bytes[k_idx] == b'z' { b'a' } else { b'z' };
        tampered_keyid.envelope.signatures[0].keyid =
            String::from_utf8(keyid_bytes).expect("ascii keyid");
        prop_assert!(!verify_receipt(&tampered_keyid, &pk_hex).expect("tampered keyid"));
    }

    #[test]
    fn prop_signed_changelog_tamper_resistance(
        seed in any::<[u8; 32]>(),
        other_seed in any::<[u8; 32]>(),
        repo_suffix in arb_actor(),
        commit_sha in "[0-9a-f]{40}",
        what in "[a-zA-Z0-9 _-]{3,24}",
        why in "[a-zA-Z0-9 _-]{3,24}",
        sig_flip_idx in any::<usize>(),
        keyid_flip_idx in any::<usize>(),
        flip_mask in 1u8..=255u8,
    ) {
        prop_assume!(seed != other_seed);

        let signer = ReceiptSigner::from_seed_bytes(seed);
        let other = ReceiptSigner::from_seed_bytes(other_seed);
        let entry = sign_changelog_entry(
            &signer,
            ChangeLogRecordInput {
                repo: format!("acme/{repo_suffix}"),
                pr_number: Some(99),
                commit_sha,
                what_changed: what,
                why_changed: why,
                checks_ran: vec!["sql_lint".to_string(), "trifork".to_string()],
                ai_council_passed: true,
                approved_by: "alice".to_string(),
                approval_source: "github_pr".to_string(),
                gate_action: GateAction::AutoMergeAllowed,
                receipt_id: Some("rcpt-0123456789abcdef".to_string()),
            },
        )
        .expect("sign changelog");

        let pk_hex = signer.public_key_hex();
        prop_assert!(verify_changelog_entry(&entry, &pk_hex).expect("verify genuine"));
        prop_assert!(!verify_changelog_entry(&entry, &other.public_key_hex()).expect("other key"));

        // 1. Mutate payload field -> MUST fail verification.
        let mut tampered_payload = entry.clone();
        tampered_payload.what_changed.push('!');
        prop_assert!(!verify_changelog_entry(&tampered_payload, &pk_hex).expect("tampered field"));

        // 2. Mutate any byte in signature -> MUST fail verification.
        let mut sig_bytes = hex::decode(&entry.signature_hex).expect("decode sig hex");
        let s_idx = sig_flip_idx % sig_bytes.len();
        sig_bytes[s_idx] ^= flip_mask;
        let mut tampered_sig = entry.clone();
        tampered_sig.signature_hex = hex::encode(sig_bytes);
        prop_assert!(!verify_changelog_entry(&tampered_sig, &pk_hex).expect("tampered sig"));

        // 3. Mutate key_id -> MUST fail verification.
        let mut tampered_keyid = entry.clone();
        let mut kid_bytes = tampered_keyid.key_id.clone().into_bytes();
        let k_idx = keyid_flip_idx % kid_bytes.len();
        kid_bytes[k_idx] = if kid_bytes[k_idx] == b'x' { b'y' } else { b'x' };
        tampered_keyid.key_id = String::from_utf8(kid_bytes).expect("ascii keyid");
        prop_assert!(!verify_changelog_entry(&tampered_keyid, &pk_hex).expect("tampered keyid"));
    }

    // -----------------------------------------------------------------------
    // 3. SQL Migration Linter Properties
    // -----------------------------------------------------------------------

    #[test]
    fn prop_sql_lint_safe_additive_migrations_always_pass(
        table in arb_sql_ident(),
        nullable_col in arb_sql_ident(),
        defaulted_col in arb_sql_ident(),
        idx_name in arb_sql_ident(),
        col_type in arb_sql_type(),
        default_val in arb_sql_constant_default(),
    ) {
        prop_assume!(nullable_col != defaulted_col);
        let sql = format!(
            "SET LOCAL lock_timeout = '2s';\n\
             ALTER TABLE {table} ADD COLUMN {nullable_col} {col_type};\n\
             ALTER TABLE {table} ADD COLUMN {defaulted_col} {col_type} NOT NULL DEFAULT {default_val};\n\
             CREATE INDEX CONCURRENTLY {idx_name} ON {table} ({defaulted_col});"
        );
        let report = lint_sql_migrations(&[("001_safe.sql".to_string(), sql)]);
        prop_assert!(report.passed, "expected safe additive SQL to pass: {:?}", report.findings);
        prop_assert_eq!(report.risk_floor, RiskLevel::Low);
        prop_assert!(report.findings.is_empty());
    }

    #[test]
    fn prop_sql_lint_always_flags_drop_table_critical(
        table in arb_sql_ident(),
        if_exists in any::<bool>(),
    ) {
        let clause = if if_exists { "IF EXISTS " } else { "" };
        let sql = format!("DROP TABLE {clause}{table};");
        let report = lint_sql_migrations(&[("001_drop.sql".to_string(), sql)]);
        prop_assert!(!report.passed);
        prop_assert_eq!(report.risk_floor, RiskLevel::Critical);
        prop_assert!(report.findings.iter().any(|f| f.rule_id == "FW-SQL-002" && f.severity == RiskLevel::Critical));
    }

    #[test]
    fn prop_sql_lint_always_flags_add_column_not_null_without_default(
        table in arb_sql_ident(),
        col in arb_sql_ident(),
        col_type in arb_sql_type(),
    ) {
        let sql = format!(
            "SET LOCAL lock_timeout = '2s';\n\
             ALTER TABLE {table} ADD COLUMN {col} {col_type} NOT NULL;"
        );
        let report = lint_sql_migrations(&[("001_not_null.sql".to_string(), sql)]);
        prop_assert!(!report.passed);
        prop_assert!(report.risk_floor >= RiskLevel::High);
        prop_assert!(report.findings.iter().any(|f| f.rule_id == "FW-SQL-003" && f.severity == RiskLevel::High));
    }

    #[test]
    fn prop_sql_lint_always_flags_non_concurrent_create_index(
        table in arb_sql_ident(),
        col in arb_sql_ident(),
        idx in arb_sql_ident(),
        unique in any::<bool>(),
    ) {
        let uniq = if unique { "UNIQUE " } else { "" };
        let sql = format!(
            "SET LOCAL lock_timeout = '2s';\n\
             CREATE {uniq}INDEX {idx} ON {table} ({col});"
        );
        let report = lint_sql_migrations(&[("001_idx.sql".to_string(), sql)]);
        prop_assert!(!report.passed);
        prop_assert!(report.risk_floor >= RiskLevel::High);
        prop_assert!(report.findings.iter().any(|f| f.rule_id == "FW-SQL-001" && f.severity == RiskLevel::High));
    }

    #[test]
    fn prop_sql_lint_ignores_hazardous_keywords_in_comments_and_strings(
        table in arb_sql_ident(),
        col in arb_sql_ident(),
    ) {
        let sql = format!(
            "-- DROP TABLE {table};\n\
             /* ALTER TABLE {table} DROP COLUMN {col}; CREATE INDEX idx ON {table}({col}); */\n\
             SELECT 'DROP TABLE {table}; TRUNCATE {table};';"
        );
        let report = lint_sql_migrations(&[("001_comments.sql".to_string(), sql)]);
        prop_assert!(report.passed);
        prop_assert_eq!(report.risk_floor, RiskLevel::Low);
        prop_assert!(report.findings.is_empty());
    }

    // -----------------------------------------------------------------------
    // 4. Differential Test: lint_sql_migrations vs evaluate_migration_governance
    // -----------------------------------------------------------------------

    #[test]
    fn prop_differential_sql_lint_and_migration_governance_parity(
        table in arb_sql_ident(),
        col in arb_sql_ident(),
        col_type in arb_sql_type(),
        default_val in arb_sql_constant_default(),
        kind in 0u8..=5u8,
    ) {
        let sql = match kind {
            // Critical: DROP TABLE
            0 => format!("DROP TABLE {table};"),
            // Critical: ALTER TABLE ... DROP COLUMN
            1 => format!("SET LOCAL lock_timeout = '2s';\nALTER TABLE {table} DROP COLUMN {col};"),
            // High: ADD COLUMN ... NOT NULL without default
            2 => format!("SET LOCAL lock_timeout = '2s';\nALTER TABLE {table} ADD COLUMN {col} {col_type} NOT NULL;"),
            // High: ALTER COLUMN ... TYPE
            3 => format!("SET LOCAL lock_timeout = '2s';\nALTER TABLE {table} ALTER COLUMN {col} TYPE TEXT;"),
            // Safe additive nullable column
            4 => format!("SET LOCAL lock_timeout = '2s';\nALTER TABLE {table} ADD COLUMN {col} {col_type};"),
            // Safe additive column with constant default
            _ => format!("SET LOCAL lock_timeout = '2s';\nALTER TABLE {table} ADD COLUMN {col} {col_type} NOT NULL DEFAULT {default_val};"),
        };

        let files = vec![("001_diff.sql".to_string(), sql)];
        let lint_report = lint_sql_migrations(&files);
        let gov_report = evaluate_migration_governance(&files);

        // Every Critical hazard flagged by lint_sql_migrations MUST be reflected as a failing
        // expand-contract governance violation in evaluate_migration_governance.
        let lint_has_critical = lint_report
            .findings
            .iter()
            .any(|f| f.severity == RiskLevel::Critical);
        if lint_has_critical {
            prop_assert!(!lint_report.passed);
            prop_assert!(!gov_report.passed);
            prop_assert!(gov_report.requires_expand_contract);
            prop_assert!(!gov_report.violations.is_empty());
            prop_assert!(gov_report.risk_floor >= RiskLevel::High);
        }

        // Exact pass/fail parity across all schema-evolution DDL kinds tested here.
        prop_assert_eq!(lint_report.passed, gov_report.passed);
        prop_assert_eq!(!lint_report.passed, gov_report.requires_expand_contract);
    }
}

/// Exhaustive Cartesian-product differential test comparing `evaluate_gate`
/// against an independent reference decision-table oracle across all
/// (ApprovalMode x RiskLevel x checks_passed x require_distinct_approver x actor scenario)
/// combinations (4 * 4 * 2 * 2 * 5 = 320 states).
#[test]
fn differential_evaluate_gate_matches_reference_oracle_full_cartesian_product() {
    let modes = [
        ApprovalMode::Shadow,
        ApprovalMode::Ask,
        ApprovalMode::Auto,
        ApprovalMode::Propose,
    ];
    let risks = [
        RiskLevel::Low,
        RiskLevel::Medium,
        RiskLevel::High,
        RiskLevel::Critical,
    ];
    let checks_states = [false, true];
    let distinct_flags = [false, true];
    let actor_scenarios: [(&str, Option<&str>); 5] = [
        ("alice", None),
        ("alice", Some("alice")),
        ("alice", Some("@ALICE")),
        ("alice", Some("bob")),
        ("alice", Some("   ")),
    ];

    let mut checked = 0usize;
    for &mode in &modes {
        for &risk in &risks {
            for &checks_passed in &checks_states {
                for &require_distinct in &distinct_flags {
                    for &(triggering, approving) in &actor_scenarios {
                        let cfg = config_with_approval(mode, require_distinct);
                        let bundle = bundle_with(
                            risk,
                            checks_passed,
                            triggering.to_string(),
                            approving.map(ToString::to_string),
                        );

                        let actual = evaluate_gate(&cfg, &bundle);
                        let (expected_distinct, expected_action) = reference_gate_oracle(
                            mode,
                            risk,
                            checks_passed,
                            require_distinct,
                            triggering,
                            approving,
                        );

                        assert_eq!(actual.effective_mode, mode);
                        assert_eq!(actual.computed_risk, risk);
                        assert_eq!(actual.checks_passed, checks_passed);
                        assert_eq!(
                            actual.distinct_approver_satisfied, expected_distinct,
                            "distinct_approver mismatch for mode={mode:?}, risk={risk:?}, checks={checks_passed}, req_distinct={require_distinct}, approver={approving:?}"
                        );
                        assert_eq!(
                            actual.action, expected_action,
                            "action mismatch for mode={mode:?}, risk={risk:?}, checks={checks_passed}, req_distinct={require_distinct}, approver={approving:?}"
                        );
                        checked += 1;
                    }
                }
            }
        }
    }

    assert_eq!(checked, 320);
}

/// Exhaustively verifies `evaluate_gate_with_primary_proof` across the full 320-state
/// Cartesian product and validates the exact 192-tuple action distribution across the 6
/// `GateAction` variants (`48 ShadowReportOnly`, `72 BlockedFailedChecks`, `24 ProposeOnly`,
/// `8 BlockedSelfApproval`, `14 AwaitHumanApproval`, `26 AutoMergeAllowed`).
#[test]
fn exhaustive_evaluate_gate_with_primary_proof_and_192_tuple_action_distribution() {
    let modes = [
        ApprovalMode::Shadow,
        ApprovalMode::Ask,
        ApprovalMode::Auto,
        ApprovalMode::Propose,
    ];
    let risks = [
        RiskLevel::Low,
        RiskLevel::Medium,
        RiskLevel::High,
        RiskLevel::Critical,
    ];
    let checks_states = [false, true];
    let distinct_flags = [false, true];
    let canonical_approvers: [(&str, Option<&str>); 3] = [
        ("alice", None),
        ("alice", Some("@ALICE")),
        ("alice", Some("bob")),
    ];

    let mut counts = std::collections::BTreeMap::<&'static str, usize>::new();
    let mut checked = 0usize;

    for &mode in &modes {
        for &risk in &risks {
            for &checks_passed in &checks_states {
                for &require_distinct in &distinct_flags {
                    for &(triggering, approving) in &canonical_approvers {
                        let cfg = config_with_approval(mode, require_distinct);
                        let empty_primary_bundle = ProofBundleInput {
                            repo: "acme/payments".to_string(),
                            pr_number: Some(42),
                            base_commit: "1111111111111111111111111111111111111111".to_string(),
                            candidate_commit: "2222222222222222222222222222222222222222"
                                .to_string(),
                            change_category: None,
                            environment: None,
                            triggering_actor: triggering.to_string(),
                            approving_actor: approving.map(ToString::to_string),
                            tri_fork: None,
                            browser: None,
                            iac: None,
                            sql_lint: None,
                            external_signals: Vec::new(),
                        };

                        // Unprivileged `evaluate_gate` MUST still fail closed on empty primary bundle.
                        let closed = evaluate_gate(&cfg, &empty_primary_bundle);
                        assert!(!closed.checks_passed);
                        if mode == ApprovalMode::Shadow {
                            assert_eq!(closed.action, GateAction::ShadowReportOnly);
                        } else {
                            assert_eq!(closed.action, GateAction::BlockedFailedChecks);
                        }

                        // Trusted internal primary proof matches the exact 192-tuple decision oracle.
                        let actual = evaluate_gate_with_primary_proof(
                            &cfg,
                            &empty_primary_bundle,
                            checks_passed,
                            risk,
                            vec!["primary-proof".to_string()],
                        );
                        let (expected_distinct, expected_action) = reference_gate_oracle(
                            mode,
                            risk,
                            checks_passed,
                            require_distinct,
                            triggering,
                            approving,
                        );
                        assert_eq!(actual.effective_mode, mode);
                        assert_eq!(actual.computed_risk, risk);
                        assert_eq!(actual.checks_passed, checks_passed);
                        assert_eq!(actual.distinct_approver_satisfied, expected_distinct);
                        assert_eq!(actual.action, expected_action);

                        let key = match actual.action {
                            GateAction::ShadowReportOnly => "shadow_report_only",
                            GateAction::BlockedFailedChecks => "blocked_failed_checks",
                            GateAction::ProposeOnly => "propose_only",
                            GateAction::BlockedSelfApproval => "blocked_self_approval",
                            GateAction::AwaitHumanApproval => "await_human_approval",
                            GateAction::AutoMergeAllowed => "auto_merge_allowed",
                        };
                        *counts.entry(key).or_default() += 1;
                        checked += 1;
                    }
                }
            }
        }
    }

    assert_eq!(checked, 192);
    assert_eq!(counts.get("shadow_report_only").copied(), Some(48));
    assert_eq!(counts.get("blocked_failed_checks").copied(), Some(72));
    assert_eq!(counts.get("propose_only").copied(), Some(24));
    assert_eq!(counts.get("blocked_self_approval").copied(), Some(8));
    assert_eq!(counts.get("await_human_approval").copied(), Some(14));
    assert_eq!(counts.get("auto_merge_allowed").copied(), Some(26));
}
