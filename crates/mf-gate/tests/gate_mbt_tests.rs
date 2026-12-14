//! Comprehensive Model-Based Testing (MBT) suite for `crates/mf-gate`.
//!
//! Exercises real execution paths (zero mocks) using `proptest` stateful action
//! sequences checked against independent reference oracles:
//! 1. Signed ChangeLog hash-chain state machine (`ChangeLogOracle`)
//! 2. Multi-step Gate verdict & SOC 2 separation-of-duties lifecycle (`GateLifecycleOracle`)
//! 3. SQL lint & expand-contract migration governance (`pgroll` / `gh-ost`) model (`SqlHazardOracle`)

use std::collections::BTreeMap;

use mf_gate::{
    evaluate_ai_council, evaluate_gate, evaluate_migration_governance, generate_ghost_command_plan,
    generate_pgroll_migration_plan, lint_sql_migrations, score_plan_json,
    sign_changelog_entry_chained, sign_receipt, verify_changelog_chain, verify_changelog_entry,
    verify_receipt, AiReviewFinding, AiReviewInput, ChangeLogRecordInput, GovernanceViolationKind,
    PgrollOperation, ReceiptSigner, ReviewerRole, SignedChangeLogEntry,
};
use mf_protocol::{
    ApprovalMode, BehavioralDiffKind, BrowserProofReport, BrowserRouteProof, DbLockProof,
    EndpointDelta, ExternalCheckSignal, FlakeVerdict, GateAction, GateDecision, MakefastConfig,
    ProofBundleInput, RiskLevel, TriForkProofReport,
};
use proptest::prelude::*;
use serde_json::json;

// ===========================================================================
// Shared Generators
// ===========================================================================

fn arb_approval_mode() -> impl Strategy<Value = ApprovalMode> {
    prop_oneof![
        Just(ApprovalMode::Shadow),
        Just(ApprovalMode::Ask),
        Just(ApprovalMode::Auto),
        Just(ApprovalMode::Propose),
    ]
}

fn arb_gate_action() -> impl Strategy<Value = GateAction> {
    prop_oneof![
        Just(GateAction::ShadowReportOnly),
        Just(GateAction::ProposeOnly),
        Just(GateAction::AwaitHumanApproval),
        Just(GateAction::AutoMergeAllowed),
        Just(GateAction::BlockedFailedChecks),
        Just(GateAction::BlockedSelfApproval),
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
    "[a-z][a-z0-9_-]{1,12}".prop_map(|s| s)
}

fn arb_commit_sha() -> impl Strategy<Value = String> {
    "[0-9a-f]{40}".prop_map(|s| s)
}

fn arb_nonempty_text() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9][a-zA-Z0-9 _.-]{1,28}".prop_map(|s| s)
}

fn arb_sql_ident() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9_]{1,10}".prop_map(|s| format!("mf_{s}"))
}

fn arb_sql_type() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("TEXT".to_string()),
        Just("INTEGER".to_string()),
        Just("BIGINT".to_string()),
        Just("BOOLEAN".to_string()),
        Just("VARCHAR(64)".to_string()),
        Just("JSONB".to_string()),
        Just("UUID".to_string()),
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

// ===========================================================================
// 1. Signed ChangeLog Hash-Chain State Machine MBT
// ===========================================================================

#[derive(Debug, Clone)]
enum TamperTarget {
    WhatChanged,
    WhyChanged,
    ApprovedBy,
    Repo,
    CommitSha,
    AiCouncilPassed,
    GateAction,
    PrevEntrySha256,
    PayloadSha256,
    SignatureBit { byte_seed: usize, flip_mask: u8 },
    KeyId,
}

#[derive(Debug, Clone)]
enum StructuralAttackKind {
    SwapAdjacent,
    ReverseChain,
    DropPrefix,
    DropMiddle,
    DuplicateEntry,
    TruncateTail,
    ForeignKeyAppend,
}

#[derive(Debug, Clone)]
enum ChangeLogAction {
    Append {
        repo_suffix: String,
        pr_number: Option<u64>,
        commit_sha: String,
        what_changed: String,
        why_changed: String,
        checks_ran: Vec<String>,
        ai_council_passed: bool,
        approved_by: String,
        approval_source: String,
        gate_action: GateAction,
        receipt_id: Option<String>,
    },
    VerifyChain,
    SaveAndReloadDisk,
    TamperAndVerify {
        index_seed: usize,
        target: TamperTarget,
    },
    StructuralAttack {
        kind: StructuralAttackKind,
        index_seed: usize,
    },
}

fn arb_tamper_target() -> impl Strategy<Value = TamperTarget> {
    prop_oneof![
        Just(TamperTarget::WhatChanged),
        Just(TamperTarget::WhyChanged),
        Just(TamperTarget::ApprovedBy),
        Just(TamperTarget::Repo),
        Just(TamperTarget::CommitSha),
        Just(TamperTarget::AiCouncilPassed),
        Just(TamperTarget::GateAction),
        Just(TamperTarget::PrevEntrySha256),
        Just(TamperTarget::PayloadSha256),
        (any::<usize>(), 1u8..=255u8).prop_map(|(byte_seed, flip_mask)| {
            TamperTarget::SignatureBit {
                byte_seed,
                flip_mask,
            }
        }),
        Just(TamperTarget::KeyId),
    ]
}

fn arb_structural_attack_kind() -> impl Strategy<Value = StructuralAttackKind> {
    prop_oneof![
        Just(StructuralAttackKind::SwapAdjacent),
        Just(StructuralAttackKind::ReverseChain),
        Just(StructuralAttackKind::DropPrefix),
        Just(StructuralAttackKind::DropMiddle),
        Just(StructuralAttackKind::DuplicateEntry),
        Just(StructuralAttackKind::TruncateTail),
        Just(StructuralAttackKind::ForeignKeyAppend),
    ]
}

fn arb_changelog_action() -> impl Strategy<Value = ChangeLogAction> {
    prop_oneof![
        5 => (
            arb_actor(),
            proptest::option::of(1u64..10_000u64),
            arb_commit_sha(),
            arb_nonempty_text(),
            arb_nonempty_text(),
            prop::collection::vec(arb_actor(), 0..4),
            any::<bool>(),
            arb_actor(),
            prop_oneof![
                Just("github_pr".to_string()),
                Just("makefast_auto".to_string()),
                Just("slack_approval".to_string()),
            ],
            arb_gate_action(),
            proptest::option::of("[0-9a-f]{16}".prop_map(|s| format!("rcpt-{s}"))),
        )
            .prop_map(
                |(
                    repo_suffix,
                    pr_number,
                    commit_sha,
                    what_changed,
                    why_changed,
                    checks_ran,
                    ai_council_passed,
                    approved_by,
                    approval_source,
                    gate_action,
                    receipt_id,
                )| ChangeLogAction::Append {
                    repo_suffix,
                    pr_number,
                    commit_sha,
                    what_changed,
                    why_changed,
                    checks_ran,
                    ai_council_passed,
                    approved_by,
                    approval_source,
                    gate_action,
                    receipt_id,
                },
            ),
        2 => Just(ChangeLogAction::VerifyChain),
        2 => Just(ChangeLogAction::SaveAndReloadDisk),
        3 => (any::<usize>(), arb_tamper_target()).prop_map(|(index_seed, target)| {
            ChangeLogAction::TamperAndVerify { index_seed, target }
        }),
        3 => (arb_structural_attack_kind(), any::<usize>()).prop_map(|(kind, index_seed)| {
            ChangeLogAction::StructuralAttack { kind, index_seed }
        }),
    ]
}

/// Independent reference model tracking expected hash-chain invariants.
#[derive(Debug, Default)]
struct ChangeLogOracle {
    expected_key_id: String,
    expected_hashes: Vec<String>,
    expected_prev_links: Vec<Option<String>>,
    expected_repos: Vec<String>,
    expected_actors: Vec<String>,
}

impl ChangeLogOracle {
    fn new(expected_key_id: String) -> Self {
        Self {
            expected_key_id,
            ..Default::default()
        }
    }

    fn record_append(&mut self, entry: &SignedChangeLogEntry) {
        let expected_prev = self.expected_hashes.last().cloned();
        self.expected_prev_links.push(expected_prev);
        self.expected_hashes.push(entry.payload_sha256.clone());
        self.expected_repos.push(entry.repo.clone());
        self.expected_actors.push(entry.approved_by.clone());
    }

    fn assert_matches_chain(&self, chain: &[SignedChangeLogEntry]) -> Result<(), TestCaseError> {
        prop_assert_eq!(chain.len(), self.expected_hashes.len());
        for (i, entry) in chain.iter().enumerate() {
            prop_assert_eq!(&entry.key_id, &self.expected_key_id);
            prop_assert_eq!(&entry.payload_sha256, &self.expected_hashes[i]);
            prop_assert_eq!(&entry.prev_entry_sha256, &self.expected_prev_links[i]);
            prop_assert_eq!(&entry.repo, &self.expected_repos[i]);
            prop_assert_eq!(&entry.approved_by, &self.expected_actors[i]);
        }
        Ok(())
    }
}

fn flip_first_hex_char(hex_str: &str) -> String {
    let mut chars: Vec<char> = hex_str.chars().collect();
    if let Some(first) = chars.first_mut() {
        *first = if *first == '0' { '1' } else { '0' };
    }
    chars.into_iter().collect()
}

fn alternate_gate_action(action: GateAction) -> GateAction {
    match action {
        GateAction::AutoMergeAllowed => GateAction::BlockedFailedChecks,
        _ => GateAction::AutoMergeAllowed,
    }
}

fn apply_tamper(entry: &mut SignedChangeLogEntry, target: &TamperTarget) {
    match target {
        TamperTarget::WhatChanged => entry.what_changed.push_str(" [tampered]"),
        TamperTarget::WhyChanged => entry.why_changed.push_str(" [tampered]"),
        TamperTarget::ApprovedBy => entry.approved_by.push_str("-spoof"),
        TamperTarget::Repo => entry.repo.push_str("-evil"),
        TamperTarget::CommitSha => entry.commit_sha = flip_first_hex_char(&entry.commit_sha),
        TamperTarget::AiCouncilPassed => entry.ai_council_passed = !entry.ai_council_passed,
        TamperTarget::GateAction => entry.gate_action = alternate_gate_action(entry.gate_action),
        TamperTarget::PrevEntrySha256 => {
            entry.prev_entry_sha256 = match &entry.prev_entry_sha256 {
                Some(prev) => Some(flip_first_hex_char(prev)),
                None => Some("a".repeat(64)),
            };
        }
        TamperTarget::PayloadSha256 => {
            entry.payload_sha256 = flip_first_hex_char(&entry.payload_sha256);
        }
        TamperTarget::SignatureBit {
            byte_seed,
            flip_mask,
        } => {
            let mut sig_bytes = hex::decode(&entry.signature_hex).expect("valid signature hex");
            let idx = *byte_seed % sig_bytes.len();
            sig_bytes[idx] ^= *flip_mask;
            entry.signature_hex = hex::encode(sig_bytes);
        }
        TamperTarget::KeyId => {
            entry.key_id.push('x');
        }
    }
}

// ===========================================================================
// 2. Multi-Step Gate Verdict & Separation-of-Duties Lifecycle MBT
// ===========================================================================

#[derive(Debug, Clone, Copy)]
enum IacScenario {
    CreateOnly,
    UpdateOnly,
    IamBoundaryChange,
    StatefulDelete,
}

#[derive(Debug, Clone, Copy)]
enum SqlScenario {
    SafeAdditive,
    MissingLockTimeout,
    NonConcurrentIndex,
    DropTable,
}

#[derive(Debug, Clone, Copy)]
enum TriForkScenario {
    Clean,
    QueryGrowth,
    BreakingDelta,
    FiveXxRegression,
    LockBudgetExceeded,
}

#[derive(Debug, Clone, Copy)]
enum BrowserScenario {
    Clean,
    VisualRegression,
}

#[derive(Debug, Clone)]
enum GateLifecycleAction {
    PushNewRevision {
        commit_sha: String,
    },
    SetIac(IacScenario),
    SetSqlLint(SqlScenario),
    SetTriFork(TriForkScenario),
    SetBrowser(BrowserScenario),
    RunAiCouncil {
        inject_secret_in_diff: bool,
        external_finding_severity: Option<(RiskLevel, bool)>,
    },
    PushExternalSignal {
        source: String,
        passed: bool,
        raised_risk: Option<RiskLevel>,
    },
    ClearAllSignals,
    ChangeBaseMode(ApprovalMode),
    SetOverride {
        key: String,
        mode: ApprovalMode,
    },
    SetContext {
        category: Option<String>,
        environment: Option<String>,
    },
    ToggleRequireDistinctApprover(bool),
    AttemptSelfApproval {
        prefix_at: bool,
        uppercase: bool,
    },
    SetDistinctApprover(String),
    SetBlankApprover,
    RevokeApproval,
    IssueAndVerifyReceipt,
}

fn arb_iac_scenario() -> impl Strategy<Value = IacScenario> {
    prop_oneof![
        Just(IacScenario::CreateOnly),
        Just(IacScenario::UpdateOnly),
        Just(IacScenario::IamBoundaryChange),
        Just(IacScenario::StatefulDelete),
    ]
}

fn arb_sql_scenario() -> impl Strategy<Value = SqlScenario> {
    prop_oneof![
        Just(SqlScenario::SafeAdditive),
        Just(SqlScenario::MissingLockTimeout),
        Just(SqlScenario::NonConcurrentIndex),
        Just(SqlScenario::DropTable),
    ]
}

fn arb_trifork_scenario() -> impl Strategy<Value = TriForkScenario> {
    prop_oneof![
        Just(TriForkScenario::Clean),
        Just(TriForkScenario::QueryGrowth),
        Just(TriForkScenario::BreakingDelta),
        Just(TriForkScenario::FiveXxRegression),
        Just(TriForkScenario::LockBudgetExceeded),
    ]
}

fn arb_browser_scenario() -> impl Strategy<Value = BrowserScenario> {
    prop_oneof![
        Just(BrowserScenario::Clean),
        Just(BrowserScenario::VisualRegression),
    ]
}

fn arb_context_key() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("dependencies".to_string()),
        Just("backend".to_string()),
        Just("production".to_string()),
        Just("staging".to_string()),
    ]
}

fn arb_gate_lifecycle_action() -> impl Strategy<Value = GateLifecycleAction> {
    prop_oneof![
        2 => arb_commit_sha().prop_map(|commit_sha| GateLifecycleAction::PushNewRevision { commit_sha }),
        3 => arb_iac_scenario().prop_map(GateLifecycleAction::SetIac),
        3 => arb_sql_scenario().prop_map(GateLifecycleAction::SetSqlLint),
        3 => arb_trifork_scenario().prop_map(GateLifecycleAction::SetTriFork),
        2 => arb_browser_scenario().prop_map(GateLifecycleAction::SetBrowser),
        3 => (
            any::<bool>(),
            proptest::option::of((arb_risk_level(), any::<bool>())),
        )
            .prop_map(|(inject_secret_in_diff, external_finding_severity)| {
                GateLifecycleAction::RunAiCouncil {
                    inject_secret_in_diff,
                    external_finding_severity,
                }
            }),
        3 => (
            prop_oneof![
                Just("llm-reviewer".to_string()),
                Just("semgrep".to_string()),
                Just("trivy".to_string()),
                Just("ci-unit".to_string()),
            ],
            any::<bool>(),
            proptest::option::of(arb_risk_level()),
        )
            .prop_map(|(source, passed, raised_risk)| GateLifecycleAction::PushExternalSignal {
                source,
                passed,
                raised_risk,
            }),
        1 => Just(GateLifecycleAction::ClearAllSignals),
        2 => arb_approval_mode().prop_map(GateLifecycleAction::ChangeBaseMode),
        2 => (arb_context_key(), arb_approval_mode())
            .prop_map(|(key, mode)| GateLifecycleAction::SetOverride { key, mode }),
        2 => (
            proptest::option::of(arb_context_key()),
            proptest::option::of(arb_context_key()),
        )
            .prop_map(|(category, environment)| GateLifecycleAction::SetContext {
                category,
                environment,
            }),
        1 => any::<bool>().prop_map(GateLifecycleAction::ToggleRequireDistinctApprover),
        3 => (any::<bool>(), any::<bool>()).prop_map(|(prefix_at, uppercase)| {
            GateLifecycleAction::AttemptSelfApproval {
                prefix_at,
                uppercase,
            }
        }),
        3 => arb_actor().prop_map(GateLifecycleAction::SetDistinctApprover),
        1 => Just(GateLifecycleAction::SetBlankApprover),
        1 => Just(GateLifecycleAction::RevokeApproval),
        2 => Just(GateLifecycleAction::IssueAndVerifyReceipt),
    ]
}

/// Independent oracle for the multi-step PR gate & separation-of-duties lifecycle.
#[derive(Debug, Clone)]
struct GateLifecycleOracle {
    base_mode: ApprovalMode,
    overrides: BTreeMap<String, ApprovalMode>,
    require_distinct_approver: bool,
    triggering_actor: String,
    approving_actor: Option<String>,
    category: Option<String>,
    environment: Option<String>,
    iac: Option<(RiskLevel, bool)>,
    sql_lint: Option<(RiskLevel, bool)>,
    tri_fork: Option<(RiskLevel, bool)>,
    browser: Option<(RiskLevel, bool)>,
    external_signals: Vec<(Option<RiskLevel>, bool)>,
}

impl GateLifecycleOracle {
    fn new(triggering_actor: String) -> Self {
        Self {
            base_mode: ApprovalMode::Ask,
            overrides: BTreeMap::new(),
            require_distinct_approver: true,
            triggering_actor,
            approving_actor: None,
            category: None,
            environment: None,
            iac: None,
            sql_lint: None,
            tri_fork: None,
            browser: None,
            external_signals: Vec::new(),
        }
    }

    fn resolve_mode(&self) -> ApprovalMode {
        if let Some(env) = &self.environment {
            if let Some(&m) = self.overrides.get(env) {
                return m;
            }
        }
        if let Some(cat) = &self.category {
            if let Some(&m) = self.overrides.get(cat) {
                return m;
            }
        }
        self.base_mode
    }

    fn expected(&self) -> (ApprovalMode, RiskLevel, bool, bool, GateAction) {
        let mode = self.resolve_mode();

        let has_primary = self.iac.is_some()
            || self.sql_lint.is_some()
            || self.tri_fork.is_some()
            || self.browser.is_some();

        let mut risk = if has_primary {
            RiskLevel::Low
        } else {
            RiskLevel::High
        };
        let mut passed = has_primary;

        for (r, p) in [self.iac, self.sql_lint, self.tri_fork, self.browser]
            .into_iter()
            .flatten()
        {
            risk = risk.max(r);
            passed &= p;
        }

        for &(ext_risk, ext_passed) in &self.external_signals {
            if let Some(r) = ext_risk {
                risk = risk.max(r);
            }
            passed &= ext_passed;
        }

        let trig_norm = self
            .triggering_actor
            .trim()
            .trim_start_matches('@')
            .to_ascii_lowercase();
        let distinct_ok = match self.approving_actor.as_deref() {
            None => false,
            Some(raw) => {
                let appr_norm = raw.trim().trim_start_matches('@').to_ascii_lowercase();
                if appr_norm.is_empty() {
                    false
                } else if self.require_distinct_approver {
                    !trig_norm.is_empty() && appr_norm != trig_norm
                } else {
                    true
                }
            }
        };

        let action = match mode {
            ApprovalMode::Shadow => GateAction::ShadowReportOnly,
            ApprovalMode::Propose => {
                if passed {
                    GateAction::ProposeOnly
                } else {
                    GateAction::BlockedFailedChecks
                }
            }
            ApprovalMode::Ask => {
                if !passed {
                    GateAction::BlockedFailedChecks
                } else if self.approving_actor.is_some() && !distinct_ok {
                    GateAction::BlockedSelfApproval
                } else if distinct_ok {
                    GateAction::AutoMergeAllowed
                } else {
                    GateAction::AwaitHumanApproval
                }
            }
            ApprovalMode::Auto => {
                if !passed {
                    GateAction::BlockedFailedChecks
                } else if self.approving_actor.is_some() && !distinct_ok {
                    GateAction::BlockedSelfApproval
                } else if risk == RiskLevel::Low || distinct_ok {
                    GateAction::AutoMergeAllowed
                } else {
                    GateAction::AwaitHumanApproval
                }
            }
        };

        (mode, risk, passed, distinct_ok, action)
    }

    fn assert_matches(&self, actual: &GateDecision) -> Result<(), TestCaseError> {
        let (exp_mode, exp_risk, exp_passed, exp_distinct, exp_action) = self.expected();
        prop_assert_eq!(actual.effective_mode, exp_mode);
        prop_assert_eq!(actual.computed_risk, exp_risk);
        prop_assert_eq!(actual.checks_passed, exp_passed);
        prop_assert_eq!(actual.distinct_approver_satisfied, exp_distinct);
        prop_assert_eq!(actual.action, exp_action);
        Ok(())
    }
}

fn build_iac_plan_json(scenario: IacScenario) -> String {
    let plan = match scenario {
        IacScenario::CreateOnly => json!({
            "terraform_version": "1.8.0 (OpenTofu)",
            "resource_changes": [{
                "address": "aws_instance.worker",
                "type": "aws_instance",
                "change": { "actions": ["create"], "before": null, "after": {} }
            }]
        }),
        IacScenario::UpdateOnly => json!({
            "terraform_version": "1.8.0",
            "resource_changes": [{
                "address": "aws_instance.worker",
                "type": "aws_instance",
                "change": { "actions": ["update"], "before": {}, "after": {} }
            }]
        }),
        IacScenario::IamBoundaryChange => json!({
            "terraform_version": "1.8.0 (OpenTofu)",
            "resource_changes": [{
                "address": "aws_iam_role_policy.deploy",
                "type": "aws_iam_role_policy",
                "change": { "actions": ["update"], "before": {}, "after": {} }
            }]
        }),
        IacScenario::StatefulDelete => json!({
            "terraform_version": "1.8.0 (OpenTofu)",
            "resource_changes": [{
                "address": "aws_db_instance.primary",
                "type": "aws_db_instance",
                "change": { "actions": ["delete"], "before": {}, "after": null }
            }]
        }),
    };
    plan.to_string()
}

fn build_sql_for_scenario(scenario: SqlScenario) -> String {
    match scenario {
        SqlScenario::SafeAdditive => {
            "SET LOCAL lock_timeout = '2s';\nALTER TABLE mf_orders ADD COLUMN mf_note TEXT;"
                .to_string()
        }
        SqlScenario::MissingLockTimeout => {
            "ALTER TABLE mf_orders ADD COLUMN mf_note TEXT;".to_string()
        }
        SqlScenario::NonConcurrentIndex => {
            "SET LOCAL lock_timeout = '2s';\nCREATE INDEX mf_idx_orders ON mf_orders (mf_note);"
                .to_string()
        }
        SqlScenario::DropTable => "DROP TABLE mf_orders;".to_string(),
    }
}

fn build_trifork_for_scenario(scenario: TriForkScenario) -> TriForkProofReport {
    match scenario {
        TriForkScenario::Clean => TriForkProofReport {
            total_exchanges: 10,
            identical_count: 10,
            auto_masked_noise_paths: Vec::new(),
            deltas: Vec::new(),
            breaking_deltas: 0,
            base_5xx_count: 0,
            candidate_5xx_count: 0,
            base_sql_queries: 10,
            candidate_sql_queries: 10,
            db_lock_proof: None,
            passed: true,
        },
        TriForkScenario::QueryGrowth => TriForkProofReport {
            total_exchanges: 10,
            identical_count: 10,
            auto_masked_noise_paths: Vec::new(),
            deltas: Vec::new(),
            breaking_deltas: 0,
            base_5xx_count: 0,
            candidate_5xx_count: 0,
            base_sql_queries: 10,
            candidate_sql_queries: 14,
            db_lock_proof: None,
            passed: true,
        },
        TriForkScenario::BreakingDelta => TriForkProofReport {
            total_exchanges: 10,
            identical_count: 9,
            auto_masked_noise_paths: Vec::new(),
            deltas: vec![EndpointDelta {
                exchange_id: "ex-1".to_string(),
                method: "GET".to_string(),
                path: "/v1/orders".to_string(),
                base_status: 200,
                candidate_status: 200,
                kind: BehavioralDiffKind::JsonFieldRemoved,
                json_path: "$.total_cents".to_string(),
                base_summary: "int".to_string(),
                candidate_summary: "missing".to_string(),
                is_breaking: true,
            }],
            breaking_deltas: 1,
            base_5xx_count: 0,
            candidate_5xx_count: 0,
            base_sql_queries: 10,
            candidate_sql_queries: 10,
            db_lock_proof: None,
            passed: false,
        },
        TriForkScenario::FiveXxRegression => TriForkProofReport {
            total_exchanges: 10,
            identical_count: 8,
            auto_masked_noise_paths: Vec::new(),
            deltas: Vec::new(),
            breaking_deltas: 2,
            base_5xx_count: 0,
            candidate_5xx_count: 2,
            base_sql_queries: 10,
            candidate_sql_queries: 10,
            db_lock_proof: None,
            passed: false,
        },
        TriForkScenario::LockBudgetExceeded => TriForkProofReport {
            total_exchanges: 10,
            identical_count: 10,
            auto_masked_noise_paths: Vec::new(),
            deltas: Vec::new(),
            breaking_deltas: 0,
            base_5xx_count: 0,
            candidate_5xx_count: 0,
            base_sql_queries: 10,
            candidate_sql_queries: 10,
            db_lock_proof: Some(DbLockProof {
                migration_files_applied: 1,
                max_access_exclusive_ms: 850,
                max_allowed_lock_ms: 250,
                blocked_queries_observed: 4,
                passed: false,
            }),
            passed: false,
        },
    }
}

fn build_browser_for_scenario(scenario: BrowserScenario) -> BrowserProofReport {
    match scenario {
        BrowserScenario::Clean => BrowserProofReport {
            seed: 42,
            viewport: (1280, 720),
            routes_checked: 1,
            pixel_identical_routes: 1,
            true_regressions: 0,
            flakes_quarantined: 0,
            route_proofs: vec![BrowserRouteProof {
                route: "/".to_string(),
                base_dom_sha256: "a".repeat(64),
                candidate_dom_sha256: "a".repeat(64),
                base_png_sha256: "b".repeat(64),
                candidate_png_sha256: "b".repeat(64),
                diff_pixels: 0,
                console_errors_added: 0,
                unmatched_network_requests: 0,
                verdict: FlakeVerdict::DeterministicPass,
            }],
            passed: true,
        },
        BrowserScenario::VisualRegression => BrowserProofReport {
            seed: 42,
            viewport: (1280, 720),
            routes_checked: 1,
            pixel_identical_routes: 0,
            true_regressions: 1,
            flakes_quarantined: 0,
            route_proofs: vec![BrowserRouteProof {
                route: "/checkout".to_string(),
                base_dom_sha256: "a".repeat(64),
                candidate_dom_sha256: "c".repeat(64),
                base_png_sha256: "b".repeat(64),
                candidate_png_sha256: "d".repeat(64),
                diff_pixels: 420,
                console_errors_added: 1,
                unmatched_network_requests: 0,
                verdict: FlakeVerdict::TrueCandidateRegression,
            }],
            passed: false,
        },
    }
}

// ===========================================================================
// 3. SQL Lint & Migration Governance (`pgroll` / `gh-ost`) Model MBT
// ===========================================================================

#[derive(Debug, Clone)]
enum SqlStmtAction {
    SetSessionLockTimeout(u64),
    SetLocalLockTimeout(u64),
    SetUnsafeLockTimeoutZero,
    SetUnsafeLockTimeoutHuge,
    ResetLockTimeout,
    CommitTx,
    SafeAddNullableCol {
        table: String,
        col: String,
        col_type: String,
    },
    SafeAddDefaultedNotNullCol {
        table: String,
        col: String,
        col_type: String,
        default_val: String,
    },
    HazardAddNotNullNoDefault {
        table: String,
        col: String,
        col_type: String,
    },
    HazardDropColumn {
        table: String,
        col: String,
    },
    HazardRenameColumn {
        table: String,
        old_col: String,
        new_col: String,
    },
    HazardAlterColumnType {
        table: String,
        col: String,
        new_type: String,
    },
    HazardSetNotNull {
        table: String,
        col: String,
    },
    SafeCreateIndexConcurrently {
        table: String,
        col: String,
        idx: String,
    },
    HazardCreateIndexBlocking {
        table: String,
        col: String,
        idx: String,
        unique: bool,
    },
    HazardDropTable {
        table: String,
    },
    HazardRenameTable {
        old_table: String,
        new_table: String,
    },
    HazardAlterTableRenameTo {
        old_table: String,
        new_table: String,
    },
    HazardAddFkWithoutNotValid {
        table: String,
        col: String,
        ref_table: String,
        constraint: String,
    },
    SafeAddFkNotValid {
        table: String,
        col: String,
        ref_table: String,
        constraint: String,
    },
}

fn arb_sql_stmt_action() -> impl Strategy<Value = SqlStmtAction> {
    prop_oneof![
        2 => (1u64..=5000u64).prop_map(SqlStmtAction::SetSessionLockTimeout),
        2 => (1u64..=5000u64).prop_map(SqlStmtAction::SetLocalLockTimeout),
        1 => Just(SqlStmtAction::SetUnsafeLockTimeoutZero),
        1 => Just(SqlStmtAction::SetUnsafeLockTimeoutHuge),
        1 => Just(SqlStmtAction::ResetLockTimeout),
        1 => Just(SqlStmtAction::CommitTx),
        3 => (arb_sql_ident(), arb_sql_ident(), arb_sql_type()).prop_map(
            |(table, col, col_type)| SqlStmtAction::SafeAddNullableCol {
                table,
                col,
                col_type,
            },
        ),
        3 => (
            arb_sql_ident(),
            arb_sql_ident(),
            arb_sql_type(),
            arb_sql_constant_default(),
        )
            .prop_map(|(table, col, col_type, default_val)| {
                SqlStmtAction::SafeAddDefaultedNotNullCol {
                    table,
                    col,
                    col_type,
                    default_val,
                }
            }),
        2 => (arb_sql_ident(), arb_sql_ident(), arb_sql_type()).prop_map(
            |(table, col, col_type)| SqlStmtAction::HazardAddNotNullNoDefault {
                table,
                col,
                col_type,
            },
        ),
        2 => (arb_sql_ident(), arb_sql_ident())
            .prop_map(|(table, col)| SqlStmtAction::HazardDropColumn { table, col }),
        2 => (arb_sql_ident(), arb_sql_ident(), arb_sql_ident()).prop_map(
            |(table, old_col, new_col)| SqlStmtAction::HazardRenameColumn {
                table,
                old_col,
                new_col,
            },
        ),
        2 => (arb_sql_ident(), arb_sql_ident(), arb_sql_type()).prop_map(
            |(table, col, new_type)| SqlStmtAction::HazardAlterColumnType {
                table,
                col,
                new_type,
            },
        ),
        2 => (arb_sql_ident(), arb_sql_ident())
            .prop_map(|(table, col)| SqlStmtAction::HazardSetNotNull { table, col }),
        2 => (arb_sql_ident(), arb_sql_ident(), arb_sql_ident()).prop_map(|(table, col, idx)| {
            SqlStmtAction::SafeCreateIndexConcurrently { table, col, idx }
        }),
        2 => (
            arb_sql_ident(),
            arb_sql_ident(),
            arb_sql_ident(),
            any::<bool>(),
        )
            .prop_map(|(table, col, idx, unique)| {
                SqlStmtAction::HazardCreateIndexBlocking {
                    table,
                    col,
                    idx,
                    unique,
                }
            }),
        1 => arb_sql_ident().prop_map(|table| SqlStmtAction::HazardDropTable { table }),
        1 => (arb_sql_ident(), arb_sql_ident()).prop_map(|(old_table, new_table)| {
            SqlStmtAction::HazardRenameTable {
                old_table,
                new_table,
            }
        }),
        1 => (arb_sql_ident(), arb_sql_ident()).prop_map(|(old_table, new_table)| {
            SqlStmtAction::HazardAlterTableRenameTo {
                old_table,
                new_table,
            }
        }),
        1 => (
            arb_sql_ident(),
            arb_sql_ident(),
            arb_sql_ident(),
            arb_sql_ident(),
        )
            .prop_map(|(table, col, ref_table, constraint)| {
                SqlStmtAction::HazardAddFkWithoutNotValid {
                    table,
                    col,
                    ref_table,
                    constraint,
                }
            }),
        1 => (
            arb_sql_ident(),
            arb_sql_ident(),
            arb_sql_ident(),
            arb_sql_ident(),
        )
            .prop_map(|(table, col, ref_table, constraint)| {
                SqlStmtAction::SafeAddFkNotValid {
                    table,
                    col,
                    ref_table,
                    constraint,
                }
            }),
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExpectedPgrollOpKind {
    AddColumn { nullable: bool, expects_up: bool },
    AlterColumn,
    DropColumn,
    RawSql { on_complete: bool },
}

/// Independent SQL hazard & migration governance oracle.
#[derive(Debug, Default)]
struct SqlHazardOracle {
    session_lock_timeout: bool,
    local_lock_timeout: bool,
    first_unguarded_ddl_stmt: Option<usize>,
    expected_lint_findings: Vec<(&'static str, RiskLevel)>,
    expected_gov_violations: Vec<(&'static str, GovernanceViolationKind, RiskLevel)>,
    expected_pgroll_ops: Vec<ExpectedPgrollOpKind>,
    expected_two_phase: bool,
    stmt_count: usize,
}

impl SqlHazardOracle {
    fn step(&mut self, action: &SqlStmtAction) -> String {
        let idx = self.stmt_count;
        self.stmt_count += 1;

        match action {
            SqlStmtAction::SetSessionLockTimeout(ms) => {
                self.session_lock_timeout = true;
                format!("SET lock_timeout = '{ms}ms';")
            }
            SqlStmtAction::SetLocalLockTimeout(ms) => {
                self.local_lock_timeout = true;
                format!("SET LOCAL lock_timeout = '{ms}ms';")
            }
            SqlStmtAction::SetUnsafeLockTimeoutZero => {
                self.session_lock_timeout = false;
                self.local_lock_timeout = false;
                "SET lock_timeout = '0ms';".to_string()
            }
            SqlStmtAction::SetUnsafeLockTimeoutHuge => {
                self.session_lock_timeout = false;
                self.local_lock_timeout = false;
                "SET lock_timeout = '10s';".to_string()
            }
            SqlStmtAction::ResetLockTimeout => {
                self.session_lock_timeout = false;
                self.local_lock_timeout = false;
                "RESET lock_timeout;".to_string()
            }
            SqlStmtAction::CommitTx => {
                self.local_lock_timeout = false;
                "COMMIT;".to_string()
            }
            SqlStmtAction::SafeAddNullableCol {
                table,
                col,
                col_type,
            } => {
                self.record_ddl_lock_check(idx);
                self.expected_pgroll_ops
                    .push(ExpectedPgrollOpKind::AddColumn {
                        nullable: true,
                        expects_up: false,
                    });
                format!("ALTER TABLE {table} ADD COLUMN {col} {col_type};")
            }
            SqlStmtAction::SafeAddDefaultedNotNullCol {
                table,
                col,
                col_type,
                default_val,
            } => {
                self.record_ddl_lock_check(idx);
                self.expected_pgroll_ops
                    .push(ExpectedPgrollOpKind::AddColumn {
                        nullable: false,
                        expects_up: true,
                    });
                format!(
                    "ALTER TABLE {table} ADD COLUMN {col} {col_type} NOT NULL DEFAULT {default_val};"
                )
            }
            SqlStmtAction::HazardAddNotNullNoDefault {
                table,
                col,
                col_type,
            } => {
                self.record_ddl_lock_check(idx);
                self.expected_lint_findings
                    .push(("MF-SQL-003", RiskLevel::High));
                self.expected_gov_violations.push((
                    "MF-GOV-001",
                    GovernanceViolationKind::AddColumnNotNullWithoutDefault,
                    RiskLevel::High,
                ));
                self.expected_pgroll_ops
                    .push(ExpectedPgrollOpKind::AddColumn {
                        nullable: false,
                        expects_up: true,
                    });
                self.expected_two_phase = true;
                format!("ALTER TABLE {table} ADD COLUMN {col} {col_type} NOT NULL;")
            }
            SqlStmtAction::HazardDropColumn { table, col } => {
                self.record_ddl_lock_check(idx);
                self.expected_lint_findings
                    .push(("MF-SQL-002", RiskLevel::Critical));
                self.expected_gov_violations.push((
                    "MF-GOV-002",
                    GovernanceViolationKind::DropColumnRequiresContractWindow,
                    RiskLevel::High,
                ));
                self.expected_pgroll_ops
                    .push(ExpectedPgrollOpKind::DropColumn);
                self.expected_two_phase = true;
                format!("ALTER TABLE {table} DROP COLUMN {col};")
            }
            SqlStmtAction::HazardRenameColumn {
                table,
                old_col,
                new_col,
            } => {
                self.record_ddl_lock_check(idx);
                self.expected_lint_findings
                    .push(("MF-SQL-002", RiskLevel::Critical));
                self.expected_gov_violations.push((
                    "MF-GOV-003",
                    GovernanceViolationKind::RenameColumnBreaksLiveReaders,
                    RiskLevel::Critical,
                ));
                self.expected_pgroll_ops
                    .push(ExpectedPgrollOpKind::AlterColumn);
                self.expected_two_phase = true;
                format!("ALTER TABLE {table} RENAME COLUMN {old_col} TO {new_col};")
            }
            SqlStmtAction::HazardAlterColumnType {
                table,
                col,
                new_type,
            } => {
                self.record_ddl_lock_check(idx);
                self.expected_lint_findings
                    .push(("MF-SQL-003", RiskLevel::High));
                self.expected_gov_violations.push((
                    "MF-GOV-004",
                    GovernanceViolationKind::AlterColumnTypeBreaksLiveReaders,
                    RiskLevel::High,
                ));
                self.expected_pgroll_ops
                    .push(ExpectedPgrollOpKind::AlterColumn);
                self.expected_two_phase = true;
                format!("ALTER TABLE {table} ALTER COLUMN {col} TYPE {new_type};")
            }
            SqlStmtAction::HazardSetNotNull { table, col } => {
                self.record_ddl_lock_check(idx);
                self.expected_lint_findings
                    .push(("MF-SQL-003", RiskLevel::High));
                self.expected_gov_violations.push((
                    "MF-GOV-001",
                    GovernanceViolationKind::SetNotNullWithoutExpandBackfill,
                    RiskLevel::High,
                ));
                self.expected_pgroll_ops
                    .push(ExpectedPgrollOpKind::AlterColumn);
                self.expected_two_phase = true;
                format!("ALTER TABLE {table} ALTER COLUMN {col} SET NOT NULL;")
            }
            SqlStmtAction::SafeCreateIndexConcurrently { table, col, idx: i } => {
                self.record_ddl_lock_check(idx);
                self.expected_pgroll_ops
                    .push(ExpectedPgrollOpKind::RawSql { on_complete: true });
                format!("CREATE INDEX CONCURRENTLY {i} ON {table} ({col});")
            }
            SqlStmtAction::HazardCreateIndexBlocking {
                table,
                col,
                idx: i,
                unique,
            } => {
                self.record_ddl_lock_check(idx);
                self.expected_lint_findings
                    .push(("MF-SQL-001", RiskLevel::High));
                self.expected_pgroll_ops
                    .push(ExpectedPgrollOpKind::RawSql { on_complete: false });
                let uniq = if *unique { "UNIQUE " } else { "" };
                format!("CREATE {uniq}INDEX {i} ON {table} ({col});")
            }
            SqlStmtAction::HazardDropTable { table } => {
                self.expected_lint_findings
                    .push(("MF-SQL-002", RiskLevel::Critical));
                self.expected_gov_violations.push((
                    "MF-GOV-005",
                    GovernanceViolationKind::DropOrRenameTableBreaksLiveReaders,
                    RiskLevel::Critical,
                ));
                self.expected_pgroll_ops
                    .push(ExpectedPgrollOpKind::RawSql { on_complete: false });
                self.expected_two_phase = true;
                format!("DROP TABLE {table};")
            }
            SqlStmtAction::HazardRenameTable {
                old_table,
                new_table,
            } => {
                self.record_ddl_lock_check(idx);
                self.expected_lint_findings
                    .push(("MF-SQL-002", RiskLevel::Critical));
                self.expected_gov_violations.push((
                    "MF-GOV-005",
                    GovernanceViolationKind::DropOrRenameTableBreaksLiveReaders,
                    RiskLevel::Critical,
                ));
                self.expected_pgroll_ops
                    .push(ExpectedPgrollOpKind::RawSql { on_complete: false });
                self.expected_two_phase = true;
                format!("RENAME TABLE {old_table} TO {new_table};")
            }
            SqlStmtAction::HazardAlterTableRenameTo {
                old_table,
                new_table,
            } => {
                self.record_ddl_lock_check(idx);
                self.expected_lint_findings
                    .push(("MF-SQL-002", RiskLevel::Critical));
                self.expected_gov_violations.push((
                    "MF-GOV-005",
                    GovernanceViolationKind::DropOrRenameTableBreaksLiveReaders,
                    RiskLevel::Critical,
                ));
                self.expected_pgroll_ops
                    .push(ExpectedPgrollOpKind::RawSql { on_complete: false });
                self.expected_two_phase = true;
                format!("ALTER TABLE {old_table} RENAME TO {new_table};")
            }
            SqlStmtAction::HazardAddFkWithoutNotValid {
                table,
                col,
                ref_table,
                constraint,
            } => {
                self.record_ddl_lock_check(idx);
                self.expected_lint_findings
                    .push(("MF-SQL-004", RiskLevel::Medium));
                self.expected_pgroll_ops
                    .push(ExpectedPgrollOpKind::RawSql { on_complete: false });
                format!(
                    "ALTER TABLE {table} ADD CONSTRAINT {constraint} FOREIGN KEY ({col}) REFERENCES {ref_table} (id);"
                )
            }
            SqlStmtAction::SafeAddFkNotValid {
                table,
                col,
                ref_table,
                constraint,
            } => {
                self.record_ddl_lock_check(idx);
                self.expected_pgroll_ops
                    .push(ExpectedPgrollOpKind::RawSql { on_complete: false });
                format!(
                    "ALTER TABLE {table} ADD CONSTRAINT {constraint} FOREIGN KEY ({col}) REFERENCES {ref_table} (id) NOT VALID;"
                )
            }
        }
    }

    fn record_ddl_lock_check(&mut self, stmt_idx: usize) {
        if !(self.session_lock_timeout || self.local_lock_timeout)
            && self.first_unguarded_ddl_stmt.is_none()
        {
            self.first_unguarded_ddl_stmt = Some(stmt_idx);
        }
    }

    fn finalized_lint_findings(&self) -> Vec<(&'static str, RiskLevel)> {
        let mut all = self.expected_lint_findings.clone();
        if self.first_unguarded_ddl_stmt.is_some() {
            all.push(("MF-SQL-005", RiskLevel::Medium));
        }
        all
    }
}

// ===========================================================================
// Proptest Stateful MBT Suites
// ===========================================================================

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// MBT 1a: Signed ChangeLog hash-chain state machine checked against `ChangeLogOracle`.
    #[test]
    fn mbt_signed_changelog_hash_chain_state_machine(
        seed in any::<[u8; 32]>(),
        other_seed in any::<[u8; 32]>(),
        actions in prop::collection::vec(arb_changelog_action(), 1..=20),
    ) {
        prop_assume!(seed != other_seed);

        let signer = ReceiptSigner::from_seed_bytes(seed);
        let other_signer = ReceiptSigner::from_seed_bytes(other_seed);
        let pk_hex = signer.public_key_hex();
        let other_pk_hex = other_signer.public_key_hex();

        let dir = tempfile::tempdir().expect("tempdir for changelog persistence");
        let persist_path = dir.path().join("changelog_chain.json");

        let mut chain: Vec<SignedChangeLogEntry> = Vec::new();
        let mut oracle = ChangeLogOracle::new(signer.key_id());

        for action in actions {
            match action {
                ChangeLogAction::Append {
                    repo_suffix,
                    pr_number,
                    commit_sha,
                    what_changed,
                    why_changed,
                    checks_ran,
                    ai_council_passed,
                    approved_by,
                    approval_source,
                    gate_action,
                    receipt_id,
                } => {
                    let prev_sha = chain.last().map(|e| e.payload_sha256.as_str());
                    let entry = sign_changelog_entry_chained(
                        &signer,
                        ChangeLogRecordInput {
                            repo: format!("acme/{repo_suffix}"),
                            pr_number,
                            commit_sha,
                            what_changed,
                            why_changed,
                            checks_ran,
                            ai_council_passed,
                            approved_by,
                            approval_source,
                            gate_action,
                            receipt_id,
                        },
                        prev_sha,
                    )
                    .expect("sign chained changelog entry");

                    prop_assert!(verify_changelog_entry(&entry, &pk_hex).expect("verify entry"));
                    prop_assert!(!verify_changelog_entry(&entry, &other_pk_hex).expect("wrong key"));

                    oracle.record_append(&entry);
                    chain.push(entry);

                    oracle.assert_matches_chain(&chain)?;
                    prop_assert!(verify_changelog_chain(&chain, &pk_hex).expect("verify chain"));
                }

                ChangeLogAction::VerifyChain => {
                    oracle.assert_matches_chain(&chain)?;
                    prop_assert!(verify_changelog_chain(&chain, &pk_hex).expect("verify chain"));
                    let wrong_key_ok = verify_changelog_chain(&chain, &other_pk_hex)
                        .expect("verify chain with wrong key");
                    prop_assert_eq!(wrong_key_ok, chain.is_empty());
                }

                ChangeLogAction::SaveAndReloadDisk => {
                    let raw = serde_json::to_vec_pretty(&chain).expect("serialize chain");
                    std::fs::write(&persist_path, &raw).expect("write chain to disk");
                    let disk_bytes = std::fs::read(&persist_path).expect("read chain from disk");
                    let reloaded: Vec<SignedChangeLogEntry> =
                        serde_json::from_slice(&disk_bytes).expect("deserialize chain");

                    prop_assert_eq!(&reloaded, &chain);
                    oracle.assert_matches_chain(&reloaded)?;
                    prop_assert!(
                        verify_changelog_chain(&reloaded, &pk_hex).expect("verify reloaded chain")
                    );
                    chain = reloaded;
                }

                ChangeLogAction::TamperAndVerify { index_seed, target } => {
                    if !chain.is_empty() {
                        let k = index_seed % chain.len();
                        let mut tampered = chain.clone();
                        apply_tamper(&mut tampered[k], &target);

                        prop_assert!(
                            !verify_changelog_entry(&tampered[k], &pk_hex)
                                .expect("verify tampered entry"),
                            "tampered entry at index {} ({:?}) unexpectedly passed",
                            k,
                            target
                        );
                        prop_assert!(
                            !verify_changelog_chain(&tampered, &pk_hex)
                                .expect("verify tampered chain"),
                            "tampered chain at index {} ({:?}) unexpectedly passed",
                            k,
                            target
                        );
                    }
                }

                ChangeLogAction::StructuralAttack { kind, index_seed } => {
                    match kind {
                        StructuralAttackKind::SwapAdjacent => {
                            if chain.len() >= 2 {
                                let k = index_seed % (chain.len() - 1);
                                let mut attacked = chain.clone();
                                attacked.swap(k, k + 1);
                                prop_assert!(
                                    !verify_changelog_chain(&attacked, &pk_hex)
                                        .expect("verify swapped chain")
                                );
                            }
                        }
                        StructuralAttackKind::ReverseChain => {
                            if chain.len() >= 2 {
                                let mut attacked = chain.clone();
                                attacked.reverse();
                                prop_assert!(
                                    !verify_changelog_chain(&attacked, &pk_hex)
                                        .expect("verify reversed chain")
                                );
                            }
                        }
                        StructuralAttackKind::DropPrefix => {
                            if chain.len() >= 2 {
                                let attacked = chain[1..].to_vec();
                                prop_assert!(
                                    !verify_changelog_chain(&attacked, &pk_hex)
                                        .expect("verify headless chain")
                                );
                            }
                        }
                        StructuralAttackKind::DropMiddle => {
                            if chain.len() >= 3 {
                                let k = 1 + (index_seed % (chain.len() - 2));
                                let mut attacked = chain.clone();
                                attacked.remove(k);
                                prop_assert!(
                                    !verify_changelog_chain(&attacked, &pk_hex)
                                        .expect("verify gapped chain")
                                );
                            }
                        }
                        StructuralAttackKind::DuplicateEntry => {
                            if !chain.is_empty() {
                                let k = index_seed % chain.len();
                                let mut attacked = chain.clone();
                                let dup = attacked[k].clone();
                                attacked.insert(k + 1, dup);
                                prop_assert!(
                                    !verify_changelog_chain(&attacked, &pk_hex)
                                        .expect("verify duplicated chain")
                                );
                            }
                        }
                        StructuralAttackKind::TruncateTail => {
                            if chain.len() >= 2 {
                                // Positive hash-chain invariant: any genesis-anchored prefix is valid.
                                let prefix = &chain[..chain.len() - 1];
                                prop_assert!(
                                    verify_changelog_chain(prefix, &pk_hex)
                                        .expect("verify valid prefix")
                                );
                            }
                        }
                        StructuralAttackKind::ForeignKeyAppend => {
                            let prev_sha = chain.last().map(|e| e.payload_sha256.as_str());
                            let foreign_entry = sign_changelog_entry_chained(
                                &other_signer,
                                ChangeLogRecordInput {
                                    repo: "acme/foreign".to_string(),
                                    pr_number: Some(999),
                                    commit_sha: "f".repeat(40),
                                    what_changed: "foreign append".to_string(),
                                    why_changed: "cross-key attack".to_string(),
                                    checks_ran: vec!["sql_lint".to_string()],
                                    ai_council_passed: true,
                                    approved_by: "mallory".to_string(),
                                    approval_source: "github_pr".to_string(),
                                    gate_action: GateAction::AutoMergeAllowed,
                                    receipt_id: None,
                                },
                                prev_sha,
                            )
                            .expect("sign foreign entry");
                            let mut attacked = chain.clone();
                            attacked.push(foreign_entry);
                            prop_assert!(
                                !verify_changelog_chain(&attacked, &pk_hex)
                                    .expect("verify mixed-key chain")
                            );
                        }
                    }
                }
            }
        }
    }

    /// MBT 1b: Invalid/empty changelog fields always return `Err(InvalidInput)` and never corrupt an existing chain.
    #[test]
    fn mbt_signed_changelog_rejects_invalid_inputs_without_corrupting_chain(
        seed in any::<[u8; 32]>(),
        blank_field in 0u8..6u8,
        valid_appends in 1usize..=5usize,
    ) {
        let signer = ReceiptSigner::from_seed_bytes(seed);
        let pk_hex = signer.public_key_hex();
        let mut chain = Vec::new();

        for i in 0..valid_appends {
            let prev = chain.last().map(|e: &SignedChangeLogEntry| e.payload_sha256.as_str());
            let entry = sign_changelog_entry_chained(
                &signer,
                ChangeLogRecordInput {
                    repo: "acme/core".to_string(),
                    pr_number: Some(i as u64 + 1),
                    commit_sha: format!("{i:040x}"),
                    what_changed: format!("change {i}"),
                    why_changed: format!("reason {i}"),
                    checks_ran: vec!["trifork".to_string()],
                    ai_council_passed: true,
                    approved_by: "alice".to_string(),
                    approval_source: "github_pr".to_string(),
                    gate_action: GateAction::AutoMergeAllowed,
                    receipt_id: None,
                },
                prev,
            )
            .expect("valid append");
            chain.push(entry);
        }

        let mut bad = ChangeLogRecordInput {
            repo: "acme/core".to_string(),
            pr_number: Some(77),
            commit_sha: "a".repeat(40),
            what_changed: "update".to_string(),
            why_changed: "fix".to_string(),
            checks_ran: Vec::new(),
            ai_council_passed: true,
            approved_by: "bob".to_string(),
            approval_source: "github_pr".to_string(),
            gate_action: GateAction::AutoMergeAllowed,
            receipt_id: None,
        };
        match blank_field {
            0 => bad.repo = "   ".to_string(),
            1 => bad.commit_sha = "".to_string(),
            2 => bad.what_changed = "\t\n".to_string(),
            3 => bad.why_changed = " ".to_string(),
            4 => bad.approved_by = "".to_string(),
            _ => bad.approval_source = "  ".to_string(),
        }

        let prev = chain.last().map(|e| e.payload_sha256.as_str());
        prop_assert!(sign_changelog_entry_chained(&signer, bad, prev).is_err());
        prop_assert!(verify_changelog_chain(&chain, &pk_hex).expect("chain intact"));
    }

    /// MBT 2: Multi-step PR Gate Verdict & SOC 2 Separation-of-Duties Lifecycle checked against `GateLifecycleOracle`.
    #[test]
    fn mbt_gate_verdict_and_separation_of_duties_lifecycle(
        seed in any::<[u8; 32]>(),
        other_seed in any::<[u8; 32]>(),
        author in arb_actor(),
        actions in prop::collection::vec(arb_gate_lifecycle_action(), 1..=20),
    ) {
        prop_assume!(seed != other_seed);

        let signer = ReceiptSigner::from_seed_bytes(seed);
        let other_signer = ReceiptSigner::from_seed_bytes(other_seed);
        let pk_hex = signer.public_key_hex();
        let other_pk_hex = other_signer.public_key_hex();

        let mut config = MakefastConfig::named("mbt-payments-service");
        config.approval.mode = ApprovalMode::Ask;
        config.approval.require_distinct_approver = true;

        let mut bundle = ProofBundleInput {
            repo: "acme/payments".to_string(),
            pr_number: Some(101),
            base_commit: "0".repeat(40),
            candidate_commit: "1".repeat(40),
            change_category: None,
            environment: None,
            triggering_actor: author.clone(),
            approving_actor: None,
            tri_fork: None,
            browser: None,
            iac: None,
            sql_lint: None,
            external_signals: Vec::new(),
        };

        let mut oracle = GateLifecycleOracle::new(author.clone());

        // Initial empty bundle must fail closed.
        let initial = evaluate_gate(&config, &bundle);
        oracle.assert_matches(&initial)?;
        prop_assert!(!initial.checks_passed);
        prop_assert_ne!(initial.action, GateAction::AutoMergeAllowed);

        for action in actions {
            match action {
                GateLifecycleAction::PushNewRevision { commit_sha } => {
                    bundle.candidate_commit = commit_sha;
                    bundle.approving_actor = None;
                    oracle.approving_actor = None;
                }

                GateLifecycleAction::SetIac(scenario) => {
                    let plan_json = build_iac_plan_json(scenario);
                    let report = score_plan_json(&plan_json, None).expect("score IaC plan");
                    let expected_pair = match scenario {
                        IacScenario::CreateOnly => (RiskLevel::Low, true),
                        IacScenario::UpdateOnly => (RiskLevel::Medium, true),
                        IacScenario::IamBoundaryChange => (RiskLevel::High, true),
                        IacScenario::StatefulDelete => (RiskLevel::Critical, false),
                    };
                    prop_assert_eq!((report.risk_floor, report.passed_policy), expected_pair);
                    bundle.iac = Some(report);
                    oracle.iac = Some(expected_pair);
                }

                GateLifecycleAction::SetSqlLint(scenario) => {
                    let sql = build_sql_for_scenario(scenario);
                    let report = lint_sql_migrations(&[("001_mbt.sql".to_string(), sql)]);
                    let expected_pair = match scenario {
                        SqlScenario::SafeAdditive => (RiskLevel::Low, true),
                        SqlScenario::MissingLockTimeout => (RiskLevel::Medium, true),
                        SqlScenario::NonConcurrentIndex => (RiskLevel::High, false),
                        SqlScenario::DropTable => (RiskLevel::Critical, false),
                    };
                    prop_assert_eq!((report.risk_floor, report.passed), expected_pair);
                    bundle.sql_lint = Some(report);
                    oracle.sql_lint = Some(expected_pair);
                }

                GateLifecycleAction::SetTriFork(scenario) => {
                    let report = build_trifork_for_scenario(scenario);
                    let expected_pair = match scenario {
                        TriForkScenario::Clean => (RiskLevel::Low, true),
                        TriForkScenario::QueryGrowth => (RiskLevel::Medium, true),
                        TriForkScenario::BreakingDelta => (RiskLevel::High, false),
                        TriForkScenario::FiveXxRegression => (RiskLevel::Critical, false),
                        TriForkScenario::LockBudgetExceeded => (RiskLevel::Critical, false),
                    };
                    bundle.tri_fork = Some(report);
                    oracle.tri_fork = Some(expected_pair);
                }

                GateLifecycleAction::SetBrowser(scenario) => {
                    let report = build_browser_for_scenario(scenario);
                    let expected_pair = match scenario {
                        BrowserScenario::Clean => (RiskLevel::Low, true),
                        BrowserScenario::VisualRegression => (RiskLevel::High, false),
                    };
                    bundle.browser = Some(report);
                    oracle.browser = Some(expected_pair);
                }

                GateLifecycleAction::RunAiCouncil {
                    inject_secret_in_diff,
                    external_finding_severity,
                } => {
                    let diff = if inject_secret_in_diff {
                        "diff --git a/src/cfg.rs b/src/cfg.rs\n+++ b/src/cfg.rs\n+const KEY: &str = \"AKIAIOSFODNN7EXAMPLE\";\n"
                    } else {
                        "diff --git a/src/lib.rs b/src/lib.rs\n+++ b/src/lib.rs\n+pub fn ok() -> bool { true }\n"
                    };
                    let ai_in = AiReviewInput::new(&bundle).with_diff_patch(diff);
                    let base_review = evaluate_ai_council(&ai_in);
                    if inject_secret_in_diff {
                        prop_assert!(!base_review.passed);
                        prop_assert_eq!(base_review.max_severity, RiskLevel::Critical);
                    }

                    let review = if let Some((sev, blocking)) = external_finding_severity {
                        let ext = AiReviewFinding {
                            role: ReviewerRole::Security,
                            rule_id: "MF-EXT-001".to_string(),
                            severity: sev,
                            blocking,
                            title: "External LLM finding".to_string(),
                            detail: "Synthetic external LLM check".to_string(),
                            file_or_resource: Some("src/lib.rs".to_string()),
                            source: "external-llm".to_string(),
                        };
                        let merged = base_review.with_external_findings(&[ext]);
                        // Asymmetric invariant: merging external findings can never lower severity or turn FAIL -> PASS.
                        prop_assert!(merged.max_severity >= base_review.max_severity);
                        if !base_review.passed {
                            prop_assert!(!merged.passed);
                        }
                        merged
                    } else {
                        base_review
                    };

                    let signal = review.to_external_check_signal();
                    oracle
                        .external_signals
                        .push((signal.raised_risk, signal.passed));
                    bundle.external_signals.push(signal);
                }

                GateLifecycleAction::PushExternalSignal {
                    source,
                    passed,
                    raised_risk,
                } => {
                    let prev_decision = evaluate_gate(&config, &bundle);
                    let has_primary = bundle.iac.is_some()
                        || bundle.sql_lint.is_some()
                        || bundle.tri_fork.is_some()
                        || bundle.browser.is_some();

                    bundle.external_signals.push(ExternalCheckSignal {
                        source,
                        passed,
                        raised_risk,
                        summary: "mbt external signal".to_string(),
                    });
                    oracle.external_signals.push((raised_risk, passed));

                    let next_decision = evaluate_gate(&config, &bundle);
                    // Strict asymmetry: external signal can never downgrade computed risk.
                    prop_assert!(next_decision.computed_risk >= prev_decision.computed_risk);
                    if !prev_decision.checks_passed {
                        prop_assert!(!next_decision.checks_passed);
                    }
                    if !has_primary {
                        prop_assert!(next_decision.computed_risk >= RiskLevel::High);
                        prop_assert!(!next_decision.checks_passed);
                        prop_assert_ne!(next_decision.action, GateAction::AutoMergeAllowed);
                    }
                }

                GateLifecycleAction::ClearAllSignals => {
                    bundle.iac = None;
                    bundle.sql_lint = None;
                    bundle.tri_fork = None;
                    bundle.browser = None;
                    bundle.external_signals.clear();
                    oracle.iac = None;
                    oracle.sql_lint = None;
                    oracle.tri_fork = None;
                    oracle.browser = None;
                    oracle.external_signals.clear();
                }

                GateLifecycleAction::ChangeBaseMode(mode) => {
                    config.approval.mode = mode;
                    oracle.base_mode = mode;
                }

                GateLifecycleAction::SetOverride { key, mode } => {
                    config.approval.overrides.insert(key.clone(), mode);
                    oracle.overrides.insert(key, mode);
                }

                GateLifecycleAction::SetContext {
                    category,
                    environment,
                } => {
                    bundle.change_category = category.clone();
                    bundle.environment = environment.clone();
                    oracle.category = category;
                    oracle.environment = environment;
                }

                GateLifecycleAction::ToggleRequireDistinctApprover(req) => {
                    config.approval.require_distinct_approver = req;
                    oracle.require_distinct_approver = req;
                }

                GateLifecycleAction::AttemptSelfApproval {
                    prefix_at,
                    uppercase,
                } => {
                    let base = if uppercase {
                        author.to_ascii_uppercase()
                    } else {
                        author.clone()
                    };
                    let variant = if prefix_at {
                        format!("@{base}")
                    } else {
                        base
                    };
                    bundle.approving_actor = Some(variant.clone());
                    oracle.approving_actor = Some(variant);
                }

                GateLifecycleAction::SetDistinctApprover(raw_actor) => {
                    // Guarantee distinctness from triggering author.
                    let distinct = if raw_actor.eq_ignore_ascii_case(&author) {
                        format!("{raw_actor}-reviewer")
                    } else {
                        raw_actor
                    };
                    bundle.approving_actor = Some(distinct.clone());
                    oracle.approving_actor = Some(distinct);
                }

                GateLifecycleAction::SetBlankApprover => {
                    bundle.approving_actor = Some("   ".to_string());
                    oracle.approving_actor = Some("   ".to_string());
                }

                GateLifecycleAction::RevokeApproval => {
                    bundle.approving_actor = None;
                    oracle.approving_actor = None;
                }

                GateLifecycleAction::IssueAndVerifyReceipt => {
                    let decision = evaluate_gate(&config, &bundle);
                    oracle.assert_matches(&decision)?;
                    let receipt = sign_receipt(&signer, &bundle, decision.clone())
                        .expect("sign DSSE receipt");
                    prop_assert!(
                        verify_receipt(&receipt, &pk_hex).expect("verify DSSE receipt")
                    );
                    prop_assert!(
                        !verify_receipt(&receipt, &other_pk_hex)
                            .expect("verify DSSE receipt with wrong key")
                    );
                    prop_assert_eq!(receipt.decision.action, decision.action);
                    prop_assert_eq!(receipt.decision.computed_risk, decision.computed_risk);
                }
            }

            // Step-by-step invariant check against independent oracle after EVERY action.
            let decision = evaluate_gate(&config, &bundle);
            oracle.assert_matches(&decision)?;

            // Safety invariants that must hold unconditionally at every state:
            if !decision.checks_passed {
                prop_assert_ne!(decision.action, GateAction::AutoMergeAllowed);
            }
            if decision.effective_mode == ApprovalMode::Propose {
                prop_assert_ne!(decision.action, GateAction::AutoMergeAllowed);
                prop_assert_ne!(decision.action, GateAction::AwaitHumanApproval);
            }
            if decision.effective_mode == ApprovalMode::Shadow {
                prop_assert_eq!(decision.action, GateAction::ShadowReportOnly);
            }
        }
    }

    /// MBT 3a: Stateful SQL DDL sequence model checking `lint_sql_migrations`,
    /// `evaluate_migration_governance`, and `generate_pgroll_migration_plan` against `SqlHazardOracle`.
    #[test]
    fn mbt_sql_lint_and_migration_governance_pgroll_state_machine(
        stmts in prop::collection::vec(arb_sql_stmt_action(), 1..=12),
    ) {
        let mut oracle = SqlHazardOracle::default();
        let mut sql_lines = Vec::with_capacity(stmts.len());

        for action in &stmts {
            sql_lines.push(oracle.step(action));
        }

        let sql_source = sql_lines.join("\n");
        let files = vec![("001_mbt_migration.sql".to_string(), sql_source.clone())];

        // 1. Check `lint_sql_migrations` against oracle.
        let lint = lint_sql_migrations(&files);
        let expected_lint = oracle.finalized_lint_findings();

        prop_assert_eq!(lint.files_checked, 1);
        prop_assert_eq!(lint.statements_checked, oracle.stmt_count);
        prop_assert_eq!(
            lint.findings.len(),
            expected_lint.len(),
            "lint findings mismatch for SQL:\n{}\nactual={:?}\nexpected={:?}",
            sql_source,
            lint.findings,
            expected_lint
        );
        for (actual_f, (exp_rule, exp_sev)) in lint.findings.iter().zip(expected_lint.iter()) {
            prop_assert_eq!(&actual_f.rule_id, exp_rule);
            prop_assert_eq!(actual_f.severity, *exp_sev);
        }

        let expected_lint_risk = expected_lint
            .iter()
            .map(|(_, s)| *s)
            .max()
            .unwrap_or(RiskLevel::Low);
        let expected_lint_passed = !expected_lint
            .iter()
            .any(|(_, s)| matches!(s, RiskLevel::High | RiskLevel::Critical));
        prop_assert_eq!(lint.risk_floor, expected_lint_risk);
        prop_assert_eq!(lint.passed, expected_lint_passed);

        // 2. Check `evaluate_migration_governance` against oracle.
        let gov = evaluate_migration_governance(&files);
        prop_assert_eq!(gov.files_checked, 1);
        prop_assert_eq!(gov.statements_checked, oracle.stmt_count);
        prop_assert_eq!(
            gov.violations.len(),
            oracle.expected_gov_violations.len(),
            "governance violations mismatch for SQL:\n{}\nactual={:?}\nexpected={:?}",
            sql_source,
            gov.violations,
            oracle.expected_gov_violations
        );
        for (actual_v, (exp_rule, exp_kind, exp_sev)) in
            gov.violations.iter().zip(oracle.expected_gov_violations.iter())
        {
            prop_assert_eq!(&actual_v.rule_id, exp_rule);
            prop_assert_eq!(actual_v.kind, *exp_kind);
            prop_assert_eq!(actual_v.severity, *exp_sev);
        }

        let expected_gov_risk = oracle
            .expected_gov_violations
            .iter()
            .map(|(_, _, s)| *s)
            .max()
            .unwrap_or(RiskLevel::Low);
        let expected_gov_passed = oracle.expected_gov_violations.is_empty();
        prop_assert_eq!(gov.risk_floor, expected_gov_risk);
        prop_assert_eq!(gov.passed, expected_gov_passed);
        prop_assert_eq!(gov.requires_expand_contract, !expected_gov_passed);

        // 3. Check `generate_pgroll_migration_plan` against oracle.
        let pgroll_res = generate_pgroll_migration_plan("001_mbt_migration", &sql_source);
        if oracle.expected_pgroll_ops.is_empty() {
            // Only session/tx control statements -> pgroll must reject with InvalidMigration.
            prop_assert!(pgroll_res.is_err());
            prop_assert!(gov.pgroll_plans.is_empty());
        } else {
            let plan = pgroll_res.expect("pgroll plan should succeed for non-empty DDL");
            prop_assert_eq!(gov.pgroll_plans.len(), 1);
            prop_assert_eq!(&gov.pgroll_plans[0], &plan);
            prop_assert_eq!(
                plan.requires_two_phase_rollout,
                oracle.expected_two_phase,
                "pgroll requires_two_phase_rollout mismatch for SQL:\n{}",
                sql_source
            );
            prop_assert_eq!(plan.operations.len(), oracle.expected_pgroll_ops.len());

            for (actual_op, exp_op) in plan.operations.iter().zip(oracle.expected_pgroll_ops.iter()) {
                match (actual_op, exp_op) {
                    (
                        PgrollOperation::AddColumn(op),
                        ExpectedPgrollOpKind::AddColumn {
                            nullable,
                            expects_up,
                        },
                    ) => {
                        prop_assert_eq!(op.column.nullable, *nullable);
                        prop_assert_eq!(op.up.is_some(), *expects_up);
                    }
                    (PgrollOperation::AlterColumn(op), ExpectedPgrollOpKind::AlterColumn) => {
                        prop_assert!(!op.dual_write_trigger.trigger_name.is_empty());
                        prop_assert!(!op.up.is_empty());
                        prop_assert!(!op.down.is_empty());
                    }
                    (PgrollOperation::DropColumn(op), ExpectedPgrollOpKind::DropColumn) => {
                        prop_assert!(!op.column.is_empty());
                    }
                    (
                        PgrollOperation::RawSql(op),
                        ExpectedPgrollOpKind::RawSql { on_complete },
                    ) => {
                        prop_assert_eq!(op.on_complete, *on_complete);
                        prop_assert!(!op.up.is_empty());
                    }
                    (actual, expected) => {
                        prop_assert!(
                            false,
                            "pgroll op mismatch: actual={:?}, expected={:?}\nSQL:\n{}",
                            actual,
                            expected,
                            sql_source
                        );
                    }
                }
            }

            // JSON round-trip validity invariant.
            let pretty = plan.to_json_pretty().expect("serialize pgroll JSON");
            let parsed: serde_json::Value =
                serde_json::from_str(&pretty).expect("valid pgroll JSON");
            prop_assert_eq!(parsed["name"].as_str(), Some("001_mbt_migration"));
            prop_assert_eq!(
                parsed["requires_two_phase_rollout"].as_bool(),
                Some(oracle.expected_two_phase)
            );
        }
    }

    /// MBT 3b: `gh-ost` online DDL plan synthesis model verifying load-shedding bounds,
    /// ALTER clause normalization, atomic cutover, rollback safety, and POSIX shell quoting.
    #[test]
    fn mbt_ghost_online_ddl_plan_synthesis(
        host in "[a-z][a-z0-9.-]{2,20}",
        database in arb_sql_ident(),
        table in arb_sql_ident(),
        col in arb_sql_ident(),
        col_type in prop_oneof![
            Just("VARCHAR(64) NULL".to_string()),
            Just("BIGINT NOT NULL DEFAULT 0".to_string()),
            Just("TEXT".to_string()),
        ],
        wrap_in_alter_table in any::<bool>(),
        quote_table_backticks in any::<bool>(),
        max_load in prop_oneof![
            Just(0u32),
            Just(1u32),
            2u32..500u32,
            Just(u32::MAX),
        ],
    ) {
        let raw_table = if quote_table_backticks {
            format!("`{table}`")
        } else {
            table.clone()
        };
        let bare_clause = format!("ADD COLUMN {col} {col_type}");
        let input_clause = if wrap_in_alter_table {
            format!("ALTER TABLE {table} {bare_clause};")
        } else {
            format!("{bare_clause};")
        };

        let plan = generate_ghost_command_plan(&host, &database, &raw_table, &input_clause, max_load);

        let expected_max_load = max_load.max(1);
        let expected_critical_load = expected_max_load
            .saturating_mul(2)
            .max(expected_max_load.saturating_add(10));

        prop_assert_eq!(&plan.binary, "gh-ost");
        prop_assert_eq!(&plan.host, &host);
        prop_assert_eq!(&plan.database, &database);
        prop_assert_eq!(&plan.table, &table);
        prop_assert_eq!(plan.max_load_threads_running, expected_max_load);
        prop_assert_eq!(plan.critical_load_threads_running, expected_critical_load);
        prop_assert!(plan.critical_load_threads_running >= plan.max_load_threads_running);
        prop_assert_eq!(plan.chunk_size, 1000);
        prop_assert_eq!(&plan.cut_over, "atomic");
        prop_assert!(!plan.initially_drop_old_table);
        prop_assert!(
            !plan.alter_clause.to_ascii_uppercase().starts_with("ALTER TABLE"),
            "expected ALTER TABLE prefix to be stripped, got: {}",
            plan.alter_clause
        );
        prop_assert!(!plan.alter_clause.ends_with(';'));

        // Verify required safety flags are present in args and rendered command line.
        let cmd = plan.command_line();
        prop_assert!(cmd.starts_with("gh-ost "));
        for flag in [
            format!("--host={host}"),
            format!("--database={database}"),
            format!("--table={table}"),
            format!("--max-load=Threads_running={expected_max_load}"),
            format!("--critical-load=Threads_running={expected_critical_load}"),
            "--chunk-size=1000".to_string(),
            "--cut-over=atomic".to_string(),
            "--initially-drop-old-table=false".to_string(),
            "--execute".to_string(),
        ] {
            prop_assert!(plan.args.iter().any(|a| a == &flag), "missing flag {}", flag);
            prop_assert!(cmd.contains(&flag), "command_line missing {}: {}", flag, cmd);
        }
        // `--alter=...` contains spaces so POSIX quoting MUST wrap it in single quotes.
        prop_assert!(cmd.contains("'--alter="));
    }
}
