//! Model-Based Testing (MBT) suite for `mf-rollout`:
//!
//! 1. **`FlakyTestStore` Quarantine Lifecycle State Machine**:
//!    Arbitrary sequences of pass/fail observations, Twin-Fork verdicts, quarantine checks,
//!    commit count queries, quarantine releases, TIA test-plan filtering, listing, and
//!    SQLite WAL store reloads verified against an independent `FlakyStoreOracle`.
//!
//! 2. **Multi-Batch `SpeculativeMergeQueue` State Machine**:
//!    Arbitrary multi-batch sequences of PR enqueues (new, in-place queued updates,
//!    re-enqueue of evicted PRs with fixed/broken commits, no-op re-enqueue of merged PRs),
//!    speculative bisection batch processing, status queries, and SQLite WAL reloads verified
//!    against an independent `MergeQueueOracle`.
//!
//! 3. **`ReleaseFeedbackStore` & Progressive `CanaryEvaluator` State Machine**:
//!    Arbitrary sequences of progressive canary step evaluations (healthy promote,
//!    insufficient-sample hold, missing-baseline-p99 hold, error-rate breach rollback,
//!    p99 latency breach rollback, invalid-threshold fail-closed rollback), new candidate
//!    releases, production incident recordings, risk-floor/hint attribution queries, and
//!    SQLite WAL reloads verified against an independent `RolloutOracle`.

use std::collections::{BTreeMap, BTreeSet};

use mf_protocol::{CanaryDecisionKind, FlakeVerdict, MergeQueueEntryStatus, RiskLevel};
use mf_rollout::{
    evaluate_canary_slo, CanaryTelemetryWindow, FlakyTestStore, ReleaseFeedbackStore,
    SpeculativeMergeQueue, TestQuarantineStatus,
};
use proptest::prelude::*;
use tempfile::tempdir;

// ============================================================================
// 1. FlakyTestStore Quarantine Lifecycle State Machine
// ============================================================================

const FLAKY_RAW_TEST_IDS: &[&str] = &[
    "tests/checkout_test.rs",
    "./tests//auth_test.py",
    "pkg\\payments\\charge_test.go",
    "crates::billing::test_invoice",
    "web/__tests__/cart.spec.ts",
];

const FLAKY_COMMIT_SHAS: &[&str] = &["sha-1111", "sha-2222", "sha-3333"];
const FLAKY_LANGUAGES: &[&str] = &["rust", "python", "go", "ts"];

fn normalize_test_id_oracle(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains("::") {
        return trimmed.to_string();
    }
    trimmed
        .replace('\\', "/")
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect::<Vec<_>>()
        .join("/")
}

#[derive(Debug, Clone)]
enum FlakyAction {
    RecordPass {
        test_idx: usize,
        commit_idx: usize,
        lang_idx: usize,
    },
    RecordFail {
        test_idx: usize,
        commit_idx: usize,
        lang_idx: usize,
    },
    RecordVerdict {
        test_idx: usize,
        commit_idx: usize,
        lang_idx: usize,
        verdict: FlakeVerdict,
    },
    CheckQuarantined {
        test_idx: usize,
    },
    CheckCommitCounts {
        test_idx: usize,
        commit_idx: usize,
    },
    ReleaseQuarantine {
        test_idx: usize,
    },
    FilterPlan {
        test_indices: Vec<usize>,
    },
    ListQuarantined,
    ReloadStore,
}

fn arb_flake_verdict() -> impl Strategy<Value = FlakeVerdict> {
    prop_oneof![
        Just(FlakeVerdict::DeterministicPass),
        Just(FlakeVerdict::TrueCandidateRegression),
        Just(FlakeVerdict::PreExistingBaseFlake),
    ]
}

fn arb_flaky_action() -> impl Strategy<Value = FlakyAction> {
    let n_tests = FLAKY_RAW_TEST_IDS.len();
    let n_commits = FLAKY_COMMIT_SHAS.len();
    let n_langs = FLAKY_LANGUAGES.len();
    prop_oneof![
        4 => (0..n_tests, 0..n_commits, 0..n_langs).prop_map(|(t, c, l)| FlakyAction::RecordPass {
            test_idx: t,
            commit_idx: c,
            lang_idx: l,
        }),
        4 => (0..n_tests, 0..n_commits, 0..n_langs).prop_map(|(t, c, l)| FlakyAction::RecordFail {
            test_idx: t,
            commit_idx: c,
            lang_idx: l,
        }),
        2 => (0..n_tests, 0..n_commits, 0..n_langs, arb_flake_verdict()).prop_map(
            |(t, c, l, v)| FlakyAction::RecordVerdict {
                test_idx: t,
                commit_idx: c,
                lang_idx: l,
                verdict: v,
            }
        ),
        2 => (0..n_tests).prop_map(|t| FlakyAction::CheckQuarantined { test_idx: t }),
        2 => (0..n_tests, 0..n_commits).prop_map(|(t, c)| FlakyAction::CheckCommitCounts {
            test_idx: t,
            commit_idx: c,
        }),
        2 => (0..n_tests).prop_map(|t| FlakyAction::ReleaseQuarantine { test_idx: t }),
        2 => prop::collection::vec(0..n_tests, 0..=8)
            .prop_map(|indices| FlakyAction::FilterPlan { test_indices: indices }),
        1 => Just(FlakyAction::ListQuarantined),
        2 => Just(FlakyAction::ReloadStore),
    ]
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OracleQuarantineEntry {
    language: String,
    trigger_commit_sha: String,
}

#[derive(Default)]
struct FlakyStoreOracle {
    /// `(norm_test_id, commit_sha) -> (pass_count, fail_count)`
    observations: BTreeMap<(String, String), (u64, u64)>,
    /// Currently quarantined `norm_test_id -> entry`
    quarantined: BTreeMap<String, OracleQuarantineEntry>,
}

impl FlakyStoreOracle {
    fn record_observation(
        &mut self,
        raw_test: &str,
        language: &str,
        commit_sha: &str,
        passed: bool,
    ) -> TestQuarantineStatus {
        let norm_test = normalize_test_id_oracle(raw_test);
        let counts = self
            .observations
            .entry((norm_test.clone(), commit_sha.to_string()))
            .or_insert((0, 0));
        if passed {
            counts.0 += 1;
        } else {
            counts.1 += 1;
        }

        if counts.0 > 0 && counts.1 > 0 {
            self.quarantined.insert(
                norm_test,
                OracleQuarantineEntry {
                    language: language.to_string(),
                    trigger_commit_sha: commit_sha.to_string(),
                },
            );
            return TestQuarantineStatus::QuarantinedFlake;
        }

        if self.quarantined.contains_key(&norm_test) {
            TestQuarantineStatus::QuarantinedFlake
        } else if passed {
            TestQuarantineStatus::Healthy
        } else {
            TestQuarantineStatus::FailingDeterministic
        }
    }

    fn record_verdict(
        &mut self,
        raw_test: &str,
        language: &str,
        commit_sha: &str,
        verdict: FlakeVerdict,
    ) -> TestQuarantineStatus {
        match verdict {
            FlakeVerdict::DeterministicPass => {
                self.record_observation(raw_test, language, commit_sha, true)
            }
            FlakeVerdict::TrueCandidateRegression => {
                self.record_observation(raw_test, language, commit_sha, false)
            }
            FlakeVerdict::PreExistingBaseFlake => {
                let norm_test = normalize_test_id_oracle(raw_test);
                let counts = self
                    .observations
                    .entry((norm_test.clone(), commit_sha.to_string()))
                    .or_insert((0, 0));
                counts.1 += 1;
                self.quarantined.insert(
                    norm_test,
                    OracleQuarantineEntry {
                        language: language.to_string(),
                        trigger_commit_sha: commit_sha.to_string(),
                    },
                );
                TestQuarantineStatus::QuarantinedFlake
            }
        }
    }

    fn is_quarantined(&self, raw_test: &str) -> bool {
        let norm_test = normalize_test_id_oracle(raw_test);
        self.quarantined.contains_key(&norm_test)
    }

    fn commit_counts(&self, raw_test: &str, commit_sha: &str) -> (u64, u64) {
        let norm_test = normalize_test_id_oracle(raw_test);
        self.observations
            .get(&(norm_test, commit_sha.to_string()))
            .copied()
            .unwrap_or((0, 0))
    }

    fn total_counts_for_test(&self, norm_test: &str) -> (u64, u64) {
        self.observations
            .iter()
            .filter(|((t, _), _)| t == norm_test)
            .fold((0u64, 0u64), |(acc_p, acc_f), (_, &(p, f))| {
                (acc_p + p, acc_f + f)
            })
    }

    fn release_quarantine(&mut self, raw_test: &str) -> bool {
        let norm_test = normalize_test_id_oracle(raw_test);
        self.quarantined.remove(&norm_test).is_some()
    }

    fn filter_plan(&self, raw_tests: &[String]) -> (Vec<String>, Vec<String>) {
        let mut seen = BTreeSet::new();
        let mut must_gate = Vec::new();
        let mut quarantined_non_blocking = Vec::new();
        for raw in raw_tests {
            let norm = normalize_test_id_oracle(raw);
            if !seen.insert(norm.clone()) {
                continue;
            }
            if self.quarantined.contains_key(&norm) {
                quarantined_non_blocking.push(norm);
            } else {
                must_gate.push(norm);
            }
        }
        (must_gate, quarantined_non_blocking)
    }
}

fn assert_flaky_store_matches_oracle(
    store: &FlakyTestStore,
    oracle: &FlakyStoreOracle,
) -> Result<(), TestCaseError> {
    let listed = store
        .list_quarantined_tests()
        .expect("list_quarantined_tests");
    prop_assert_eq!(listed.len(), oracle.quarantined.len());

    for (actual, (expected_id, expected_entry)) in listed.iter().zip(oracle.quarantined.iter()) {
        let (exp_pass, exp_fail) = oracle.total_counts_for_test(expected_id);
        prop_assert_eq!(&actual.test_id, expected_id);
        prop_assert_eq!(&actual.language, &expected_entry.language);
        prop_assert_eq!(actual.status, TestQuarantineStatus::QuarantinedFlake);
        prop_assert_eq!(
            &actual.trigger_commit_sha,
            &expected_entry.trigger_commit_sha
        );
        prop_assert_eq!(actual.pass_count, exp_pass);
        prop_assert_eq!(actual.fail_count, exp_fail);
        prop_assert!(!actual.reason.is_empty());
        prop_assert!(!actual.quarantined_at_utc.is_empty());
    }

    for &raw_test in FLAKY_RAW_TEST_IDS {
        prop_assert_eq!(
            store.is_quarantined(raw_test).expect("is_quarantined"),
            oracle.is_quarantined(raw_test)
        );
        for &sha in FLAKY_COMMIT_SHAS {
            prop_assert_eq!(
                store
                    .commit_observation_counts(raw_test, sha)
                    .expect("commit_observation_counts"),
                oracle.commit_counts(raw_test, sha)
            );
        }
    }
    Ok(())
}

// ============================================================================
// 2. Multi-Batch SpeculativeMergeQueue State Machine
// ============================================================================

const MERGE_PR_POOL: &[u64] = &[101, 102, 103, 104, 105, 106, 107, 108, 109, 110];
const MERGE_AUTHORS: &[&str] = &["alice", "bob", "carol", "dave"];

#[derive(Debug, Clone)]
enum MergeQueueAction {
    EnqueuePr {
        pr_idx: usize,
        author_idx: usize,
        healthy: bool,
    },
    ProcessBatch,
    QueryQueueStatus,
    ReloadQueue,
}

fn arb_merge_queue_action() -> impl Strategy<Value = MergeQueueAction> {
    let n_prs = MERGE_PR_POOL.len();
    let n_authors = MERGE_AUTHORS.len();
    prop_oneof![
        6 => (0..n_prs, 0..n_authors, any::<bool>()).prop_map(|(pr_idx, author_idx, healthy)| {
            MergeQueueAction::EnqueuePr {
                pr_idx,
                author_idx,
                healthy,
            }
        }),
        3 => Just(MergeQueueAction::ProcessBatch),
        2 => Just(MergeQueueAction::QueryQueueStatus),
        2 => Just(MergeQueueAction::ReloadQueue),
    ]
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OracleQueueEntry {
    pr_number: u64,
    commit_sha: String,
    author: String,
    status: MergeQueueEntryStatus,
    has_eviction_reason: bool,
}

#[derive(Default)]
struct MergeQueueOracle {
    entries: Vec<OracleQueueEntry>,
    sha_health: BTreeMap<String, bool>,
}

impl MergeQueueOracle {
    fn enqueue(
        &mut self,
        pr_number: u64,
        commit_sha: String,
        author: String,
        healthy: bool,
    ) -> OracleQueueEntry {
        self.sha_health.insert(commit_sha.clone(), healthy);

        if let Some(pos) = self.entries.iter().position(|e| e.pr_number == pr_number) {
            match self.entries[pos].status {
                MergeQueueEntryStatus::ReadyToMerge | MergeQueueEntryStatus::Speculating => {
                    return self.entries[pos].clone();
                }
                MergeQueueEntryStatus::Queued => {
                    self.entries[pos].commit_sha = commit_sha;
                    self.entries[pos].author = author;
                    self.entries[pos].has_eviction_reason = false;
                    return self.entries[pos].clone();
                }
                MergeQueueEntryStatus::EvictedRegression => {
                    self.entries.remove(pos);
                }
            }
        }

        let entry = OracleQueueEntry {
            pr_number,
            commit_sha,
            author,
            status: MergeQueueEntryStatus::Queued,
            has_eviction_reason: false,
        };
        self.entries.push(entry.clone());
        entry
    }

    fn process_batch(&mut self) -> (Vec<u64>, Vec<u64>, Vec<u64>) {
        let mut active_order = Vec::new();
        let mut merged = Vec::new();
        let mut evicted = Vec::new();

        for entry in &mut self.entries {
            if matches!(
                entry.status,
                MergeQueueEntryStatus::Queued | MergeQueueEntryStatus::Speculating
            ) {
                active_order.push(entry.pr_number);
                let healthy = *self
                    .sha_health
                    .get(&entry.commit_sha)
                    .expect("sha_health registered for every enqueued commit");
                if healthy {
                    entry.status = MergeQueueEntryStatus::ReadyToMerge;
                    entry.has_eviction_reason = false;
                    merged.push(entry.pr_number);
                } else {
                    entry.status = MergeQueueEntryStatus::EvictedRegression;
                    entry.has_eviction_reason = true;
                    evicted.push(entry.pr_number);
                }
            }
        }

        (active_order, merged, evicted)
    }
}

fn assert_merge_queue_matches_oracle(
    queue: &SpeculativeMergeQueue,
    oracle: &MergeQueueOracle,
) -> Result<(), TestCaseError> {
    let actual = queue.list().expect("list merge queue");
    prop_assert_eq!(actual.len(), oracle.entries.len());

    for (item, expected) in actual.iter().zip(oracle.entries.iter()) {
        prop_assert_eq!(item.pr_number, expected.pr_number);
        prop_assert_eq!(&item.commit_sha, &expected.commit_sha);
        prop_assert_eq!(&item.author, &expected.author);
        prop_assert_eq!(item.status, expected.status);
        prop_assert_eq!(item.eviction_reason.is_some(), expected.has_eviction_reason);
    }
    Ok(())
}

// ============================================================================
// 3. ReleaseFeedbackStore & Progressive CanaryEvaluator State Machine
// ============================================================================

const CANARY_STEPS: &[u8] = &[5, 25, 50, 100];

const ROLLOUT_RAW_FILES: &[&str] = &[
    "src/checkout/payment.rs",
    "./src//auth/session.rs",
    "crates\\mf-rollout\\src\\canary.rs",
    "services/billing/tax.py",
    "web/src/cart/pricing.ts",
    "infra/gateway/router.go",
];

const ROLLOUT_PRS: &[u64] = &[201, 202, 203, 204, 205, 206];
const ROLLOUT_INCIDENTS: &[&str] = &["INC-100", "INC-101", "INC-102", "INC-103"];

fn normalize_file_path_oracle(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect::<Vec<_>>()
        .join("/")
}

#[derive(Debug, Clone, Copy)]
enum CanaryStepTelemetry {
    Healthy {
        samples_above_min: u64,
        err_delta_bps: u16,
        p99_pct_of_max: u8,
    },
    InsufficientSamples {
        sample_deficit: u64,
    },
    MissingBaselineP99,
    DegradedErrorRate {
        excess_bps: u16,
    },
    DegradedLatency {
        excess_pct: u8,
    },
    InvalidThreshold,
}

#[derive(Debug, Clone)]
enum RolloutAction {
    StartNewRelease {
        pr_idx: usize,
        file_indices: Vec<usize>,
    },
    EvaluateCanaryStep(CanaryStepTelemetry),
    RecordProductionIncident {
        pr_idx: usize,
        incident_idx: usize,
        file_indices: Vec<usize>,
    },
    QueryRiskAttribution {
        file_indices: Vec<usize>,
    },
    ReloadFeedbackStore,
}

fn arb_step_telemetry() -> impl Strategy<Value = CanaryStepTelemetry> {
    prop_oneof![
        4 => (0u64..=500, 0u16..=80, 50u8..=95).prop_map(
            |(samples_above_min, err_delta_bps, p99_pct_of_max)| CanaryStepTelemetry::Healthy {
                samples_above_min,
                err_delta_bps,
                p99_pct_of_max,
            }
        ),
        2 => (1u64..=100).prop_map(|sample_deficit| CanaryStepTelemetry::InsufficientSamples {
            sample_deficit,
        }),
        1 => Just(CanaryStepTelemetry::MissingBaselineP99),
        2 => (10u16..=500).prop_map(|excess_bps| CanaryStepTelemetry::DegradedErrorRate {
            excess_bps,
        }),
        2 => (5u8..=150).prop_map(|excess_pct| CanaryStepTelemetry::DegradedLatency {
            excess_pct,
        }),
        1 => Just(CanaryStepTelemetry::InvalidThreshold),
    ]
}

fn arb_rollout_action() -> impl Strategy<Value = RolloutAction> {
    let n_prs = ROLLOUT_PRS.len();
    let n_files = ROLLOUT_RAW_FILES.len();
    let n_incidents = ROLLOUT_INCIDENTS.len();
    prop_oneof![
        2 => (0..n_prs, prop::collection::vec(0..n_files, 1..=3)).prop_map(
            |(pr_idx, file_indices)| RolloutAction::StartNewRelease {
                pr_idx,
                file_indices,
            }
        ),
        5 => arb_step_telemetry().prop_map(RolloutAction::EvaluateCanaryStep),
        3 => (0..n_prs, 0..n_incidents, prop::collection::vec(0..n_files, 0..=3)).prop_map(
            |(pr_idx, incident_idx, file_indices)| RolloutAction::RecordProductionIncident {
                pr_idx,
                incident_idx,
                file_indices,
            }
        ),
        3 => prop::collection::vec(0..n_files, 0..=4)
            .prop_map(|file_indices| RolloutAction::QueryRiskAttribution { file_indices }),
        2 => Just(RolloutAction::ReloadFeedbackStore),
    ]
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RolloutPhase {
    InProgress {
        pr_number: u64,
        commit_sha: String,
        touched_files: Vec<String>,
        step_idx: usize,
    },
    Promoted {
        pr_number: u64,
    },
    RolledBack {
        pr_number: u64,
        at_step_weight: u8,
    },
}

struct RolloutOracle {
    phase: RolloutPhase,
    /// `(incident_id, pr_number) -> set of normalized touched files`
    incidents: BTreeMap<(String, u64), BTreeSet<String>>,
    rollback_seq: u64,
}

impl RolloutOracle {
    fn new() -> Self {
        Self {
            phase: RolloutPhase::InProgress {
                pr_number: ROLLOUT_PRS[0],
                commit_sha: "sha-init-201".to_string(),
                touched_files: vec![ROLLOUT_RAW_FILES[0].to_string()],
                step_idx: 0,
            },
            incidents: BTreeMap::new(),
            rollback_seq: 0,
        }
    }

    fn record_incident(&mut self, pr_number: u64, incident_id: &str, touched_files: &[String]) {
        let entry = self
            .incidents
            .entry((incident_id.to_string(), pr_number))
            .or_default();
        for f in touched_files {
            let norm = normalize_file_path_oracle(f);
            if !norm.is_empty() {
                entry.insert(norm);
            }
        }
    }

    fn query_attribution(
        &self,
        candidate_files: &[String],
    ) -> (RiskLevel, Vec<u64>, Vec<String>, Vec<String>) {
        let normalized: BTreeSet<String> = candidate_files
            .iter()
            .map(|f| normalize_file_path_oracle(f))
            .filter(|f| !f.is_empty())
            .collect();

        if normalized.is_empty() {
            return (RiskLevel::Low, Vec::new(), Vec::new(), Vec::new());
        }

        let mut matched_rows: BTreeSet<(String, u64)> = BTreeSet::new();
        let mut matched_prs: BTreeSet<u64> = BTreeSet::new();
        let mut matched_incidents: BTreeSet<String> = BTreeSet::new();
        let mut hotspot_files: BTreeSet<String> = BTreeSet::new();

        for ((inc_id, pr_num), files) in &self.incidents {
            for cand in &normalized {
                if files.contains(cand) {
                    matched_rows.insert((inc_id.clone(), *pr_num));
                    matched_prs.insert(*pr_num);
                    matched_incidents.insert(inc_id.clone());
                    hotspot_files.insert(cand.clone());
                }
            }
        }

        let risk = match matched_rows.len() {
            0 => RiskLevel::Low,
            1 => RiskLevel::Medium,
            _ => RiskLevel::High,
        };

        (
            risk,
            matched_prs.into_iter().collect(),
            matched_incidents.into_iter().collect(),
            hotspot_files.into_iter().collect(),
        )
    }
}

fn build_telemetry_window(
    step_weight_pct: u8,
    kind: CanaryStepTelemetry,
) -> (CanaryTelemetryWindow, CanaryDecisionKind) {
    let min_req = 100u64;
    let baseline_err = 0.01;
    let max_err_delta = 0.01; // 100 bps
    let baseline_p99 = 100.0;
    let max_p99_ratio = 1.25;

    match kind {
        CanaryStepTelemetry::Healthy {
            samples_above_min,
            err_delta_bps,
            p99_pct_of_max,
        } => {
            let err_delta = (err_delta_bps as f64) / 10_000.0; // <= 0.0080 < 0.01
            let p99_ratio = max_p99_ratio * ((p99_pct_of_max as f64) / 100.0); // <= 0.95 * 1.25
            (
                CanaryTelemetryWindow {
                    service: "checkout-api".to_string(),
                    step_weight_pct,
                    sample_count: min_req + samples_above_min,
                    min_required_samples: min_req,
                    baseline_error_rate: baseline_err,
                    canary_error_rate: baseline_err + err_delta,
                    max_error_rate_delta: max_err_delta,
                    baseline_p99_ms: baseline_p99,
                    canary_p99_ms: baseline_p99 * p99_ratio,
                    max_p99_ratio,
                },
                CanaryDecisionKind::Promote,
            )
        }
        CanaryStepTelemetry::InsufficientSamples { sample_deficit } => (
            CanaryTelemetryWindow {
                service: "checkout-api".to_string(),
                step_weight_pct,
                sample_count: min_req.saturating_sub(sample_deficit.max(1)),
                min_required_samples: min_req,
                baseline_error_rate: baseline_err,
                canary_error_rate: baseline_err + 0.5, // even bad metrics hold on insufficient samples
                max_error_rate_delta: max_err_delta,
                baseline_p99_ms: baseline_p99,
                canary_p99_ms: baseline_p99 * 3.0,
                max_p99_ratio,
            },
            CanaryDecisionKind::Hold,
        ),
        CanaryStepTelemetry::MissingBaselineP99 => (
            CanaryTelemetryWindow {
                service: "checkout-api".to_string(),
                step_weight_pct,
                sample_count: min_req + 50,
                min_required_samples: min_req,
                baseline_error_rate: baseline_err,
                canary_error_rate: baseline_err,
                max_error_rate_delta: max_err_delta,
                baseline_p99_ms: 0.0,
                canary_p99_ms: 50.0,
                max_p99_ratio,
            },
            CanaryDecisionKind::Hold,
        ),
        CanaryStepTelemetry::DegradedErrorRate { excess_bps } => {
            let excess = (excess_bps as f64) / 10_000.0;
            (
                CanaryTelemetryWindow {
                    service: "checkout-api".to_string(),
                    step_weight_pct,
                    sample_count: min_req + 50,
                    min_required_samples: min_req,
                    baseline_error_rate: baseline_err,
                    canary_error_rate: baseline_err + max_err_delta + excess,
                    max_error_rate_delta: max_err_delta,
                    baseline_p99_ms: baseline_p99,
                    canary_p99_ms: baseline_p99,
                    max_p99_ratio,
                },
                CanaryDecisionKind::Rollback,
            )
        }
        CanaryStepTelemetry::DegradedLatency { excess_pct } => {
            let ratio = max_p99_ratio + (excess_pct as f64) / 100.0;
            (
                CanaryTelemetryWindow {
                    service: "checkout-api".to_string(),
                    step_weight_pct,
                    sample_count: min_req + 50,
                    min_required_samples: min_req,
                    baseline_error_rate: baseline_err,
                    canary_error_rate: baseline_err,
                    max_error_rate_delta: max_err_delta,
                    baseline_p99_ms: baseline_p99,
                    canary_p99_ms: baseline_p99 * ratio,
                    max_p99_ratio,
                },
                CanaryDecisionKind::Rollback,
            )
        }
        CanaryStepTelemetry::InvalidThreshold => (
            CanaryTelemetryWindow {
                service: "checkout-api".to_string(),
                step_weight_pct,
                sample_count: min_req + 50,
                min_required_samples: min_req,
                baseline_error_rate: baseline_err,
                canary_error_rate: baseline_err,
                max_error_rate_delta: -0.01,
                baseline_p99_ms: baseline_p99,
                canary_p99_ms: baseline_p99,
                max_p99_ratio,
            },
            CanaryDecisionKind::Rollback,
        ),
    }
}

fn risk_level_rank(risk: RiskLevel) -> u8 {
    match risk {
        RiskLevel::Low => 0,
        RiskLevel::Medium => 1,
        RiskLevel::High => 2,
        RiskLevel::Critical => 3,
    }
}

fn assert_feedback_attribution_matches(
    store: &ReleaseFeedbackStore,
    oracle: &RolloutOracle,
    candidate_files: &[String],
) -> Result<(), TestCaseError> {
    let (exp_risk, exp_prs, exp_incidents, exp_hotspots) =
        oracle.query_attribution(candidate_files);

    let (actual_risk, actual_prs) = store
        .historical_risk_floor_for_files(candidate_files)
        .expect("historical_risk_floor_for_files");
    prop_assert_eq!(actual_risk, exp_risk);
    prop_assert_eq!(&actual_prs, &exp_prs);

    let hint = store
        .feedback_hints_for_files(candidate_files)
        .expect("feedback_hints_for_files");
    prop_assert_eq!(hint.risk_floor, exp_risk);
    prop_assert_eq!(&hint.offending_pr_numbers, &exp_prs);
    prop_assert_eq!(&hint.incident_ids, &exp_incidents);
    prop_assert_eq!(&hint.hotspot_files, &exp_hotspots);
    prop_assert!(!hint.summary.is_empty());

    Ok(())
}

// ============================================================================
// Proptest Stateful MBT Runners (SQLite WAL backed)
// ============================================================================

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn mbt_flaky_test_store_quarantine_lifecycle_state_machine(
        actions in prop::collection::vec(arb_flaky_action(), 1..=40),
    ) {
        let dir = tempdir().expect("create tempdir");
        let db_path = dir.path().join("flaky_mbt.sqlite");
        let mut store = FlakyTestStore::open(&db_path).expect("open FlakyTestStore");
        prop_assert_eq!(store.journal_mode().expect("journal_mode"), "wal");

        let mut oracle = FlakyStoreOracle::default();

        for action in actions {
            match action {
                FlakyAction::RecordPass {
                    test_idx,
                    commit_idx,
                    lang_idx,
                } => {
                    let test_id = FLAKY_RAW_TEST_IDS[test_idx];
                    let sha = FLAKY_COMMIT_SHAS[commit_idx];
                    let lang = FLAKY_LANGUAGES[lang_idx];
                    let actual = store
                        .record_test_observation(test_id, lang, sha, true)
                        .expect("record pass");
                    let expected = oracle.record_observation(test_id, lang, sha, true);
                    prop_assert_eq!(actual, expected);
                }
                FlakyAction::RecordFail {
                    test_idx,
                    commit_idx,
                    lang_idx,
                } => {
                    let test_id = FLAKY_RAW_TEST_IDS[test_idx];
                    let sha = FLAKY_COMMIT_SHAS[commit_idx];
                    let lang = FLAKY_LANGUAGES[lang_idx];
                    let actual = store
                        .record_test_observation(test_id, lang, sha, false)
                        .expect("record fail");
                    let expected = oracle.record_observation(test_id, lang, sha, false);
                    prop_assert_eq!(actual, expected);
                }
                FlakyAction::RecordVerdict {
                    test_idx,
                    commit_idx,
                    lang_idx,
                    verdict,
                } => {
                    let test_id = FLAKY_RAW_TEST_IDS[test_idx];
                    let sha = FLAKY_COMMIT_SHAS[commit_idx];
                    let lang = FLAKY_LANGUAGES[lang_idx];
                    let actual = store
                        .record_flake_verdict(test_id, lang, sha, verdict)
                        .expect("record flake verdict");
                    let expected = oracle.record_verdict(test_id, lang, sha, verdict);
                    prop_assert_eq!(actual, expected);
                }
                FlakyAction::CheckQuarantined { test_idx } => {
                    let test_id = FLAKY_RAW_TEST_IDS[test_idx];
                    let actual = store.is_quarantined(test_id).expect("is_quarantined");
                    prop_assert_eq!(actual, oracle.is_quarantined(test_id));
                }
                FlakyAction::CheckCommitCounts {
                    test_idx,
                    commit_idx,
                } => {
                    let test_id = FLAKY_RAW_TEST_IDS[test_idx];
                    let sha = FLAKY_COMMIT_SHAS[commit_idx];
                    let actual = store
                        .commit_observation_counts(test_id, sha)
                        .expect("commit_observation_counts");
                    prop_assert_eq!(actual, oracle.commit_counts(test_id, sha));
                }
                FlakyAction::ReleaseQuarantine { test_idx } => {
                    let test_id = FLAKY_RAW_TEST_IDS[test_idx];
                    let actual = store.release_quarantine(test_id).expect("release_quarantine");
                    let expected = oracle.release_quarantine(test_id);
                    prop_assert_eq!(actual, expected);
                }
                FlakyAction::FilterPlan { test_indices } => {
                    let impacted: Vec<String> = test_indices
                        .into_iter()
                        .map(|idx| FLAKY_RAW_TEST_IDS[idx].to_string())
                        .collect();
                    let plan = store
                        .filter_selected_tests_excluding_quarantined(&impacted)
                        .expect("filter_selected_tests_excluding_quarantined");
                    let (exp_gate, exp_quarantined) = oracle.filter_plan(&impacted);
                    prop_assert_eq!(plan.must_gate_tests, exp_gate);
                    prop_assert_eq!(plan.quarantined_non_blocking_tests, exp_quarantined);
                }
                FlakyAction::ListQuarantined => {
                    assert_flaky_store_matches_oracle(&store, &oracle)?;
                }
                FlakyAction::ReloadStore => {
                    drop(store);
                    store = FlakyTestStore::open(&db_path).expect("reopen FlakyTestStore");
                    prop_assert_eq!(store.journal_mode().expect("journal_mode"), "wal");
                    assert_flaky_store_matches_oracle(&store, &oracle)?;
                }
            }
        }

        // Final durability check across a fresh WAL reopen.
        drop(store);
        let reopened = FlakyTestStore::open(&db_path).expect("final reopen FlakyTestStore");
        prop_assert_eq!(reopened.journal_mode().expect("journal_mode"), "wal");
        assert_flaky_store_matches_oracle(&reopened, &oracle)?;
    }

    #[test]
    fn mbt_speculative_merge_queue_multi_batch_state_machine(
        actions in prop::collection::vec(arb_merge_queue_action(), 1..=36),
    ) {
        let dir = tempdir().expect("create tempdir");
        let db_path = dir.path().join("merge_queue_mbt.sqlite");
        let mut queue = SpeculativeMergeQueue::open(&db_path).expect("open SpeculativeMergeQueue");
        prop_assert_eq!(queue.journal_mode().expect("journal_mode"), "wal");

        let mut oracle = MergeQueueOracle::default();

        for (step, action) in actions.into_iter().enumerate() {
            match action {
                MergeQueueAction::EnqueuePr {
                    pr_idx,
                    author_idx,
                    healthy,
                } => {
                    let pr_number = MERGE_PR_POOL[pr_idx];
                    let author = MERGE_AUTHORS[author_idx];
                    let commit_sha = format!("sha-step-{step:03}-pr-{pr_number}");

                    let actual = queue
                        .enqueue(pr_number, &commit_sha, author)
                        .expect("enqueue PR");
                    let expected = oracle.enqueue(pr_number, commit_sha, author.to_string(), healthy);

                    prop_assert_eq!(actual.pr_number, expected.pr_number);
                    prop_assert_eq!(actual.commit_sha, expected.commit_sha);
                    prop_assert_eq!(actual.author, expected.author);
                    prop_assert_eq!(actual.status, expected.status);
                    prop_assert_eq!(actual.eviction_reason.is_some(), expected.has_eviction_reason);
                }
                MergeQueueAction::ProcessBatch => {
                    let (expected_active_order, expected_merged, expected_evicted) =
                        oracle.process_batch();

                    let report = queue
                        .evaluate_batch_with_bisection_report(|batch| {
                            batch.iter().all(|item| {
                                *oracle
                                    .sha_health
                                    .get(&item.commit_sha)
                                    .expect("sha registered")
                            })
                        })
                        .expect("evaluate_batch_with_bisection_report");

                    let actual_order: Vec<u64> =
                        report.items.iter().map(|i| i.pr_number).collect();
                    prop_assert_eq!(&actual_order, &expected_active_order);
                    prop_assert_eq!(&report.merged_prs, &expected_merged);
                    prop_assert_eq!(&report.evicted_prs, &expected_evicted);

                    if expected_active_order.is_empty() {
                        prop_assert_eq!(report.evaluations_run, 0);
                    } else if expected_evicted.is_empty() {
                        prop_assert_eq!(report.evaluations_run, 1);
                    } else {
                        let n = expected_active_order.len();
                        let k = expected_evicted.len();
                        let ceil_log2_n = if n <= 1 {
                            0
                        } else {
                            (usize::BITS - (n - 1).leading_zeros()) as usize
                        };
                        let max_expected_evals = (k + 1) + k * ceil_log2_n;
                        prop_assert!(report.evaluations_run >= 1);
                        prop_assert!(
                            report.evaluations_run <= max_expected_evals,
                            "bisection evaluations {} exceeded O(k log n) bound {} (n={}, k={})",
                            report.evaluations_run,
                            max_expected_evals,
                            n,
                            k
                        );
                    }

                    assert_merge_queue_matches_oracle(&queue, &oracle)?;
                }
                MergeQueueAction::QueryQueueStatus => {
                    assert_merge_queue_matches_oracle(&queue, &oracle)?;
                }
                MergeQueueAction::ReloadQueue => {
                    drop(queue);
                    queue = SpeculativeMergeQueue::open(&db_path)
                        .expect("reopen SpeculativeMergeQueue");
                    prop_assert_eq!(queue.journal_mode().expect("journal_mode"), "wal");
                    assert_merge_queue_matches_oracle(&queue, &oracle)?;
                }
            }
        }

        // Final reload + batch drain check to confirm durability and FIFO integrity.
        drop(queue);
        let reopened =
            SpeculativeMergeQueue::open(&db_path).expect("final reopen SpeculativeMergeQueue");
        prop_assert_eq!(reopened.journal_mode().expect("journal_mode"), "wal");
        assert_merge_queue_matches_oracle(&reopened, &oracle)?;

        let (_, expected_merged, expected_evicted) = oracle.process_batch();
        let final_report = reopened
            .evaluate_batch_with_bisection_report(|batch| {
                batch.iter().all(|item| {
                    *oracle
                        .sha_health
                        .get(&item.commit_sha)
                        .expect("sha registered")
                })
            })
            .expect("final batch drain");
        prop_assert_eq!(final_report.merged_prs, expected_merged);
        prop_assert_eq!(final_report.evicted_prs, expected_evicted);
        assert_merge_queue_matches_oracle(&reopened, &oracle)?;
    }

    #[test]
    fn mbt_release_feedback_and_progressive_canary_state_machine(
        actions in prop::collection::vec(arb_rollout_action(), 1..=36),
    ) {
        let dir = tempdir().expect("create tempdir");
        let db_path = dir.path().join("feedback_mbt.sqlite");
        let mut store = ReleaseFeedbackStore::open(&db_path).expect("open ReleaseFeedbackStore");
        prop_assert_eq!(store.journal_mode().expect("journal_mode"), "wal");

        let mut oracle = RolloutOracle::new();
        let mut high_water_risk: BTreeMap<usize, u8> = BTreeMap::new();

        for (step, action) in actions.into_iter().enumerate() {
            match action {
                RolloutAction::StartNewRelease {
                    pr_idx,
                    file_indices,
                } => {
                    let pr_number = ROLLOUT_PRS[pr_idx];
                    let touched_files: Vec<String> = file_indices
                        .into_iter()
                        .map(|idx| ROLLOUT_RAW_FILES[idx].to_string())
                        .collect();
                    oracle.phase = RolloutPhase::InProgress {
                        pr_number,
                        commit_sha: format!("sha-rel-{step:03}-pr-{pr_number}"),
                        touched_files,
                        step_idx: 0,
                    };
                }
                RolloutAction::EvaluateCanaryStep(telemetry_kind) => {
                    let current_weight = match &oracle.phase {
                        RolloutPhase::InProgress { step_idx, .. } => CANARY_STEPS[*step_idx],
                        RolloutPhase::Promoted { .. } => 100,
                        RolloutPhase::RolledBack { at_step_weight, .. } => *at_step_weight,
                    };

                    let (window, expected_decision) =
                        build_telemetry_window(current_weight, telemetry_kind);
                    let eval = evaluate_canary_slo(&window);
                    prop_assert_eq!(eval.decision, expected_decision);
                    prop_assert_eq!(eval.step_weight_pct, current_weight);
                    prop_assert!(!eval.reason.is_empty());

                    // Advance progressive rollout state machine if a release is currently active.
                    let current_phase = oracle.phase.clone();
                    let next_phase = match current_phase {
                        RolloutPhase::InProgress {
                            pr_number,
                            commit_sha,
                            touched_files,
                            step_idx,
                        } => match eval.decision {
                            CanaryDecisionKind::Hold => RolloutPhase::InProgress {
                                pr_number,
                                commit_sha,
                                touched_files,
                                step_idx,
                            },
                            CanaryDecisionKind::Promote => {
                                if step_idx + 1 >= CANARY_STEPS.len() {
                                    RolloutPhase::Promoted { pr_number }
                                } else {
                                    RolloutPhase::InProgress {
                                        pr_number,
                                        commit_sha,
                                        touched_files,
                                        step_idx: step_idx + 1,
                                    }
                                }
                            }
                            CanaryDecisionKind::Rollback => {
                                oracle.rollback_seq += 1;
                                let rollback_id = format!(
                                    "RB-{:03}-w{}",
                                    oracle.rollback_seq, CANARY_STEPS[step_idx]
                                );
                                store
                                    .record_canary_rollback(
                                        pr_number,
                                        &commit_sha,
                                        &rollback_id,
                                        &touched_files,
                                    )
                                    .expect("record_canary_rollback");
                                oracle.record_incident(pr_number, &rollback_id, &touched_files);
                                RolloutPhase::RolledBack {
                                    pr_number,
                                    at_step_weight: CANARY_STEPS[step_idx],
                                }
                            }
                        },
                        other => other,
                    };
                    oracle.phase = next_phase;
                }
                RolloutAction::RecordProductionIncident {
                    pr_idx,
                    incident_idx,
                    file_indices,
                } => {
                    let pr_number = ROLLOUT_PRS[pr_idx];
                    let incident_id = ROLLOUT_INCIDENTS[incident_idx];
                    let commit_sha = format!("sha-inc-{step:03}-pr-{pr_number}");
                    let touched_files: Vec<String> = file_indices
                        .into_iter()
                        .map(|idx| ROLLOUT_RAW_FILES[idx].to_string())
                        .collect();
                    store
                        .record_release_incident(pr_number, &commit_sha, incident_id, &touched_files)
                        .expect("record_release_incident");
                    oracle.record_incident(pr_number, incident_id, &touched_files);
                }
                RolloutAction::QueryRiskAttribution { file_indices } => {
                    let candidate_files: Vec<String> = file_indices
                        .iter()
                        .map(|&idx| ROLLOUT_RAW_FILES[idx].to_string())
                        .collect();
                    assert_feedback_attribution_matches(&store, &oracle, &candidate_files)?;

                    // Monotonicity invariant: historical risk floor for any single file
                    // never decreases as more rollbacks/incidents accumulate.
                    for &idx in &file_indices {
                        let (risk, _) = store
                            .historical_risk_floor_for_files(&[ROLLOUT_RAW_FILES[idx].to_string()])
                            .expect("single-file risk floor");
                        let rank = risk_level_rank(risk);
                        let prev = high_water_risk.entry(idx).or_insert(0);
                        prop_assert!(
                            rank >= *prev,
                            "risk floor regressed for file {}: {} < {}",
                            ROLLOUT_RAW_FILES[idx],
                            rank,
                            *prev
                        );
                        *prev = rank;
                    }
                }
                RolloutAction::ReloadFeedbackStore => {
                    drop(store);
                    store = ReleaseFeedbackStore::open(&db_path)
                        .expect("reopen ReleaseFeedbackStore");
                    prop_assert_eq!(store.journal_mode().expect("journal_mode"), "wal");
                    let all_files: Vec<String> =
                        ROLLOUT_RAW_FILES.iter().map(|s| (*s).to_string()).collect();
                    assert_feedback_attribution_matches(&store, &oracle, &all_files)?;
                }
            }
        }

        // Final durability check across every individual file and the full file set.
        drop(store);
        let reopened =
            ReleaseFeedbackStore::open(&db_path).expect("final reopen ReleaseFeedbackStore");
        prop_assert_eq!(reopened.journal_mode().expect("journal_mode"), "wal");
        for &raw_file in ROLLOUT_RAW_FILES {
            assert_feedback_attribution_matches(&reopened, &oracle, &[raw_file.to_string()])?;
        }
        let all_files: Vec<String> = ROLLOUT_RAW_FILES.iter().map(|s| (*s).to_string()).collect();
        assert_feedback_attribution_matches(&reopened, &oracle, &all_files)?;
    }
}
