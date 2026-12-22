//! Asymmetric risk gate engine combining internal proof subsystems, external
//! CI/scanner signals, approval modes, and SOC 2 separation-of-duties policy.

use mf_protocol::{
    ApprovalMode, GateAction, GateDecision, MakefastConfig, ProofBundleInput, RiskLevel,
};

/// Evaluates a [`ProofBundleInput`] against [`MakefastConfig`] under Makefast's
/// asymmetric risk model: external signals may strictly raise risk or fail checks,
/// never downgrade risk computed from behavioral, database, browser, or IaC proofs.
pub fn evaluate_gate(config: &MakefastConfig, input: &ProofBundleInput) -> GateDecision {
    evaluate_gate_inner(config, input, None)
}

/// Evaluates a [`ProofBundleInput`] alongside a trusted, Makefast-executed primary proof
/// outcome (such as dual-fork Split-Plane comparison, sandboxed auto-measurement, or live
/// pre-incident fix replay) that does not map directly to one of the four legacy bundle
/// fields (`tri_fork`, `browser`, `iac`, `sql_lint`).
///
/// Unlike [`evaluate_gate`], this entrypoint satisfies the primary-evidence requirement using
/// the caller-supplied `(primary_passed, primary_risk, primary_reasons)` while still enforcing
/// the exact asymmetric risk escalation, approval mode hierarchy, and SOC 2 CC8.1 separation-
/// of-duties rules across any attached primary or external signals.
pub fn evaluate_gate_with_primary_proof(
    config: &MakefastConfig,
    input: &ProofBundleInput,
    primary_passed: bool,
    primary_risk: RiskLevel,
    primary_reasons: Vec<String>,
) -> GateDecision {
    evaluate_gate_inner(
        config,
        input,
        Some((primary_passed, primary_risk, primary_reasons)),
    )
}

fn evaluate_gate_inner(
    config: &MakefastConfig,
    input: &ProofBundleInput,
    trusted_primary_proof: Option<(bool, RiskLevel, Vec<String>)>,
) -> GateDecision {
    let effective_mode = config.resolve_approval_mode(
        input.change_category.as_deref(),
        input.environment.as_deref(),
    );

    let mut computed_risk = RiskLevel::Low;
    let mut checks_passed = true;
    let mut reasons = Vec::new();

    if let Some((primary_passed, primary_risk, primary_reasons)) = trusted_primary_proof {
        computed_risk = computed_risk.max(primary_risk);
        if !primary_passed {
            checks_passed = false;
        }
        reasons.extend(primary_reasons);
    } else {
        // Fail closed when zero primary verification signals are supplied so an empty or
        // external-signals-only bundle can never report Low risk or auto-merge.
        let has_primary_evidence = input.tri_fork.is_some()
            || input.browser.is_some()
            || input.iac.is_some()
            || input.sql_lint.is_some();
        if !has_primary_evidence {
            computed_risk = computed_risk.max(RiskLevel::High);
            checks_passed = false;
            reasons.push(
                "No primary verification evidence (iac, sql_lint, tri_fork, or browser) was provided; refusing fail-open Low risk"
                    .to_string(),
            );
        }
    }

    // 1. IaC blast-radius & policy proof
    if let Some(iac) = &input.iac {
        computed_risk = computed_risk.max(iac.risk_floor);
        if iac.risk_floor > RiskLevel::Low {
            reasons.push(format!(
                "IaC ({}) risk floor is {:?} (replace={}, delete={})",
                iac.engine, iac.risk_floor, iac.actions.replace, iac.actions.delete
            ));
        }
        if !iac.passed_policy {
            checks_passed = false;
            reasons.push(format!(
                "IaC policy failed: destructive stateful or critical resource changes detected ({})",
                iac.destructive_resources.join(", ")
            ));
        }
    }

    // 2. PostgreSQL zero-downtime SQL migration lint proof
    if let Some(sql_lint) = &input.sql_lint {
        computed_risk = computed_risk.max(sql_lint.risk_floor);
        if sql_lint.risk_floor > RiskLevel::Low {
            reasons.push(format!(
                "SQL migration lint raised risk to {:?} ({} finding(s) across {} statement(s))",
                sql_lint.risk_floor,
                sql_lint.findings.len(),
                sql_lint.statements_checked
            ));
        }
        if !sql_lint.passed {
            checks_passed = false;
            reasons.push(
                "SQL migration safety check failed due to High/Critical lock or data-loss findings"
                    .to_string(),
            );
        }
    }

    // 3. L7 Tri-Fork behavioral & database lock proof
    if let Some(tf) = &input.tri_fork {
        let lock_failed = tf.db_lock_proof.as_ref().is_some_and(|lp| !lp.passed);
        let five_xx_increased = tf.candidate_5xx_count > tf.base_5xx_count;

        let tf_risk = if five_xx_increased || lock_failed {
            RiskLevel::Critical
        } else if tf.breaking_deltas > 0 || !tf.passed {
            RiskLevel::High
        } else if !tf.deltas.is_empty() || tf.candidate_sql_queries > tf.base_sql_queries {
            RiskLevel::Medium
        } else {
            RiskLevel::Low
        };

        computed_risk = computed_risk.max(tf_risk);

        if five_xx_increased {
            reasons.push(format!(
                "Tri-fork replay observed 5xx regression (base={}, candidate={})",
                tf.base_5xx_count, tf.candidate_5xx_count
            ));
        }
        if lock_failed {
            if let Some(lp) = &tf.db_lock_proof {
                reasons.push(format!(
                    "Database migration lock proof failed ({}ms > {}ms max allowed)",
                    lp.max_access_exclusive_ms, lp.max_allowed_lock_ms
                ));
            }
        }
        if tf.breaking_deltas > 0 {
            reasons.push(format!(
                "Tri-fork replay detected {} breaking API behavioral delta(s)",
                tf.breaking_deltas
            ));
        } else if tf_risk == RiskLevel::Medium {
            reasons.push(format!(
                "Tri-fork replay observed non-breaking deltas ({}) or SQL query growth ({} -> {})",
                tf.deltas.len(),
                tf.base_sql_queries,
                tf.candidate_sql_queries
            ));
        }

        if !tf.passed || lock_failed {
            checks_passed = false;
            reasons.push("Tri-fork behavioral/lock proof check failed".to_string());
        }
    }

    // 4. Deterministic browser harness & DeFlaker proof
    if let Some(browser) = &input.browser {
        if browser.true_regressions > 0 || !browser.passed {
            computed_risk = computed_risk.max(RiskLevel::High);
            reasons.push(format!(
                "Browser proof flagged {} true visual/DOM regression(s)",
                browser.true_regressions
            ));
        }
        if !browser.passed {
            checks_passed = false;
            reasons.push("Browser harness proof check failed".to_string());
        }
    }

    // 5. External CI / security / LLM review signals (STRICTLY ASYMMETRIC)
    for sig in &input.external_signals {
        if let Some(sig_risk) = sig.raised_risk {
            if sig_risk > computed_risk {
                computed_risk = sig_risk;
                reasons.push(format!(
                    "External signal '{}' escalated risk to {:?}: {}",
                    sig.source, sig_risk, sig.summary
                ));
            } else if sig_risk < computed_risk {
                reasons.push(format!(
                    "External signal '{}' reported {:?} (ignored downgrade; asymmetric risk remains {:?})",
                    sig.source, sig_risk, computed_risk
                ));
            }
        }
        if !sig.passed {
            checks_passed = false;
            reasons.push(format!(
                "External signal '{}' failed: {}",
                sig.source, sig.summary
            ));
        }
    }

    // 6. SOC 2 CC8.1 separation-of-duties evaluation (normalized handle + case-insensitive)
    let triggering_trimmed = input.triggering_actor.trim();
    let triggering_norm = triggering_trimmed
        .trim_start_matches('@')
        .to_ascii_lowercase();
    let distinct_approver_satisfied = match input.approving_actor.as_deref() {
        Some(approver) => {
            let approver_norm = approver.trim().trim_start_matches('@').to_ascii_lowercase();
            if approver_norm.is_empty() {
                false
            } else if config.approval.require_distinct_approver {
                !triggering_norm.is_empty() && approver_norm != triggering_norm
            } else {
                true
            }
        }
        None => false,
    };

    if input.approving_actor.is_some() && !distinct_approver_satisfied {
        reasons.push(format!(
            "SOC 2 separation-of-duties violation: approving_actor {:?} must be non-empty and distinct from triggering_actor '{}'",
            input.approving_actor, triggering_trimmed
        ));
    }

    // 7. Resolve final GateAction according to mode & risk hierarchy
    let action = if effective_mode == ApprovalMode::Shadow {
        reasons.push(format!(
            "Shadow calibration mode active: reporting verdict (checks_passed={}, risk={:?}) without blocking merge",
            checks_passed, computed_risk
        ));
        GateAction::ShadowReportOnly
    } else if !checks_passed {
        GateAction::BlockedFailedChecks
    } else if effective_mode == ApprovalMode::Propose {
        reasons.push(
            "Propose mode active: reporting proof bundle without opening or merging automatically"
                .to_string(),
        );
        GateAction::ProposeOnly
    } else if input.approving_actor.is_some() && !distinct_approver_satisfied {
        GateAction::BlockedSelfApproval
    } else {
        match effective_mode {
            ApprovalMode::Auto => {
                if computed_risk == RiskLevel::Low {
                    reasons.push(
                        "All proof checks passed with Low risk in Auto mode; auto-merge allowed"
                            .to_string(),
                    );
                    GateAction::AutoMergeAllowed
                } else if distinct_approver_satisfied {
                    reasons.push(format!(
                        "Elevated {:?} risk in Auto mode satisfied by distinct human approver",
                        computed_risk
                    ));
                    GateAction::AutoMergeAllowed
                } else {
                    reasons.push(format!(
                        "Computed risk {:?} exceeds Low threshold for unattended Auto merge; escalating to human approval",
                        computed_risk
                    ));
                    GateAction::AwaitHumanApproval
                }
            }
            ApprovalMode::Ask => {
                if distinct_approver_satisfied {
                    reasons.push(
                        "All proof checks passed and human approval requirement satisfied"
                            .to_string(),
                    );
                    GateAction::AutoMergeAllowed
                } else {
                    reasons.push(
                        "All proof checks passed; awaiting human approval in Ask mode".to_string(),
                    );
                    GateAction::AwaitHumanApproval
                }
            }
            ApprovalMode::Shadow | ApprovalMode::Propose => unreachable!(),
        }
    };

    GateDecision {
        effective_mode,
        computed_risk,
        checks_passed,
        distinct_approver_satisfied,
        action,
        reasons,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mf_protocol::{
        ExternalCheckSignal, IacBlastRadiusReport, ResourceActionCounts, TriForkProofReport,
    };

    fn sample_config(toml_extra: &str) -> MakefastConfig {
        let raw = format!(
            r#"
[project]
name = "payments-core"

{toml_extra}
"#
        );
        MakefastConfig::from_toml_str(&raw).expect("valid config")
    }

    fn base_bundle() -> ProofBundleInput {
        ProofBundleInput {
            repo: "acme/payments-core".to_string(),
            pr_number: Some(42),
            base_commit: "1111111".to_string(),
            candidate_commit: "2222222".to_string(),
            change_category: None,
            environment: None,
            triggering_actor: "claude-agent".to_string(),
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

    #[test]
    fn empty_proof_bundle_fails_closed_and_never_auto_merges() {
        let empty = ProofBundleInput {
            repo: "acme/payments-core".to_string(),
            pr_number: Some(42),
            base_commit: "1111111".to_string(),
            candidate_commit: "2222222".to_string(),
            change_category: None,
            environment: None,
            triggering_actor: "claude-agent".to_string(),
            approving_actor: Some("distinct-human".to_string()),
            tri_fork: None,
            browser: None,
            iac: None,
            sql_lint: None,
            external_signals: Vec::new(),
        };

        for mode in ["auto", "ask", "propose"] {
            let cfg = sample_config(&format!("[approval]\nmode = \"{mode}\"\n"));
            let decision = evaluate_gate(&cfg, &empty);
            assert!(
                !decision.checks_passed,
                "empty bundle must fail checks in {mode} mode"
            );
            assert_eq!(decision.action, GateAction::BlockedFailedChecks);
        }

        let shadow_cfg = sample_config("[approval]\nmode = \"shadow\"\n");
        let shadow_decision = evaluate_gate(&shadow_cfg, &empty);
        assert!(!shadow_decision.checks_passed);
        assert_eq!(shadow_decision.action, GateAction::ShadowReportOnly);
    }

    #[test]
    fn asymmetric_external_signals_only_raise_risk_never_lower() {
        let cfg = sample_config("[approval]\nmode = \"auto\"\n");
        let mut bundle = base_bundle();
        bundle.iac = Some(IacBlastRadiusReport {
            engine: "opentofu".to_string(),
            actions: ResourceActionCounts {
                update: 1,
                ..Default::default()
            },
            destructive_resources: Vec::new(),
            iam_or_network_changes: vec!["aws_iam_policy.payments".to_string()],
            risk_floor: RiskLevel::High,
            passed_policy: true,
        });
        // An external LLM reviewer claims risk is Low — must NOT downgrade High!
        bundle.external_signals.push(ExternalCheckSignal {
            source: "llm-reviewer".to_string(),
            passed: true,
            raised_risk: Some(RiskLevel::Low),
            summary: "Looks harmless to me".to_string(),
        });

        let decision = evaluate_gate(&cfg, &bundle);
        assert_eq!(decision.computed_risk, RiskLevel::High);
        assert!(decision.checks_passed);
        assert_eq!(decision.action, GateAction::AwaitHumanApproval);
        assert!(decision
            .reasons
            .iter()
            .any(|r| r == "IaC (opentofu) risk floor is High (replace=0, delete=0)"));
        assert!(decision.reasons.iter().all(|r| !r.contains("delta_usd")));

        // Now add a SAST scanner raising risk to Critical and failing checks.
        bundle.external_signals.push(ExternalCheckSignal {
            source: "semgrep".to_string(),
            passed: false,
            raised_risk: Some(RiskLevel::Critical),
            summary: "SQL injection sink detected".to_string(),
        });
        let decision2 = evaluate_gate(&cfg, &bundle);
        assert_eq!(decision2.computed_risk, RiskLevel::Critical);
        assert!(!decision2.checks_passed);
        assert_eq!(decision2.action, GateAction::BlockedFailedChecks);
    }

    #[test]
    fn blocks_self_approval_and_allows_distinct_approver() {
        let cfg = sample_config("[approval]\nmode = \"ask\"\nrequire_distinct_approver = true\n");
        let mut bundle = base_bundle();
        bundle.triggering_actor = "alice".to_string();
        bundle.approving_actor = Some("alice".to_string());

        let self_decision = evaluate_gate(&cfg, &bundle);
        assert!(!self_decision.distinct_approver_satisfied);
        assert_eq!(self_decision.action, GateAction::BlockedSelfApproval);

        bundle.approving_actor = Some("bob".to_string());
        let distinct_decision = evaluate_gate(&cfg, &bundle);
        assert!(distinct_decision.distinct_approver_satisfied);
        assert_eq!(distinct_decision.action, GateAction::AutoMergeAllowed);
    }

    #[test]
    fn shadow_mode_always_returns_shadow_report_only_preserving_failed_checks() {
        let cfg = sample_config("[approval]\nmode = \"shadow\"\n");
        let mut bundle = base_bundle();
        bundle.tri_fork = Some(TriForkProofReport {
            total_exchanges: 20,
            identical_count: 18,
            auto_masked_noise_paths: Vec::new(),
            deltas: Vec::new(),
            breaking_deltas: 2,
            base_5xx_count: 0,
            candidate_5xx_count: 2,
            base_sql_queries: 20,
            candidate_sql_queries: 20,
            db_lock_proof: None,
            passed: false,
        });

        let decision = evaluate_gate(&cfg, &bundle);
        assert_eq!(decision.effective_mode, ApprovalMode::Shadow);
        assert_eq!(decision.computed_risk, RiskLevel::Critical);
        assert!(!decision.checks_passed);
        assert_eq!(decision.action, GateAction::ShadowReportOnly);
        assert!(!decision.reasons.is_empty());
    }

    #[test]
    fn auto_mode_merges_low_risk_and_respects_environment_override() {
        let cfg = sample_config(
            r#"
[approval]
mode = "ask"

[approval.overrides]
dependencies = "auto"
production = "ask"
"#,
        );

        let mut bundle = base_bundle();
        bundle.change_category = Some("dependencies".to_string());

        let auto_decision = evaluate_gate(&cfg, &bundle);
        assert_eq!(auto_decision.effective_mode, ApprovalMode::Auto);
        assert_eq!(auto_decision.computed_risk, RiskLevel::Low);
        assert_eq!(auto_decision.action, GateAction::AutoMergeAllowed);

        bundle.environment = Some("production".to_string());
        let prod_decision = evaluate_gate(&cfg, &bundle);
        assert_eq!(prod_decision.effective_mode, ApprovalMode::Ask);
        assert_eq!(prod_decision.action, GateAction::AwaitHumanApproval);
    }

    #[test]
    fn bundle_with_no_evidence_is_never_low_risk_or_auto_merge_allowed() {
        use crate::{evaluate_ai_council, AiReviewInput};

        let modes = [
            ("auto", ApprovalMode::Auto),
            ("ask", ApprovalMode::Ask),
            ("propose", ApprovalMode::Propose),
            ("shadow", ApprovalMode::Shadow),
        ];

        for (mode_str, expected_mode) in modes {
            let cfg = sample_config(&format!(
                "[approval]\nmode = \"{mode_str}\"\nrequire_distinct_approver = true\n"
            ));

            for approver in [None, Some("distinct-human-reviewer".to_string())] {
                let mut empty = ProofBundleInput {
                    repo: "acme/payments-core".to_string(),
                    pr_number: Some(42),
                    base_commit: "1111111".to_string(),
                    candidate_commit: "2222222".to_string(),
                    change_category: None,
                    environment: None,
                    triggering_actor: "claude-agent".to_string(),
                    approving_actor: approver.clone(),
                    tri_fork: None,
                    browser: None,
                    iac: None,
                    sql_lint: None,
                    external_signals: Vec::new(),
                };

                let plain_decision = evaluate_gate(&cfg, &empty);
                assert_eq!(plain_decision.effective_mode, expected_mode);
                assert_ne!(plain_decision.computed_risk, RiskLevel::Low);
                assert!(plain_decision.computed_risk >= RiskLevel::High);
                assert!(!plain_decision.checks_passed);
                assert_ne!(plain_decision.action, GateAction::AutoMergeAllowed);
                if expected_mode == ApprovalMode::Shadow {
                    assert_eq!(plain_decision.action, GateAction::ShadowReportOnly);
                } else {
                    assert_eq!(plain_decision.action, GateAction::BlockedFailedChecks);
                }

                // Passing external signals and a passing AI Council verdict recommending Low
                // must never turn an evidence-free bundle into Low risk or AutoMergeAllowed.
                let council = evaluate_ai_council(&AiReviewInput::new(&empty));
                assert!(council.passed);
                assert_eq!(council.max_severity, RiskLevel::Low);

                empty.external_signals.push(ExternalCheckSignal {
                    source: "ci-green".to_string(),
                    passed: true,
                    raised_risk: Some(RiskLevel::Low),
                    summary: "All external checks green".to_string(),
                });
                empty
                    .external_signals
                    .push(council.to_external_check_signal());

                let sig_decision = evaluate_gate(&cfg, &empty);
                assert_eq!(sig_decision.effective_mode, expected_mode);
                assert_ne!(sig_decision.computed_risk, RiskLevel::Low);
                assert!(sig_decision.computed_risk >= RiskLevel::High);
                assert!(!sig_decision.checks_passed);
                assert_ne!(sig_decision.action, GateAction::AutoMergeAllowed);
                if expected_mode == ApprovalMode::Shadow {
                    assert_eq!(sig_decision.action, GateAction::ShadowReportOnly);
                } else {
                    assert_eq!(sig_decision.action, GateAction::BlockedFailedChecks);
                }
            }
        }
    }
}
