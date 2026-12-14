//! Model-Based Testing (MBT) suite for `mf-control`.
//!
//! Stateful action-sequence tests against real SQLite WAL databases and real Ed25519 / HMAC-SHA256
//! cryptography, checked at every transition against independent in-memory oracles:
//!
//! 1. `JobQueue` multi-worker lease, retry, stale-lease reclamation, Ed25519 `SignedJobEnvelope`
//!    signing, completed-result persistence, and WAL reload state machine.
//! 2. `ActionAuditStore` Ed25519 hash-chain append, WAL reload, wrong-key rejection, and
//!    single-row / single-column SQLite tamper detection state machine.
//! 3. GitHub App webhook HMAC-SHA256 verification and `X-GitHub-Delivery` replay-deduplication
//!    state machine across WAL reloads.

use std::collections::{BTreeMap, BTreeSet};

use mf_control::{
    compute_github_signature, handle_github_webhook_event_with_delivery, verify_action_audit_entry,
    verify_github_signature, verify_job_envelope, ActionAuditStore, AuditSurface, ClusterJobSigner,
    ControlError, JobQueue, SignedActionAuditEntry, WebhookIngestOutcome,
};
use mf_gate::ReceiptSigner;
use mf_protocol::{JobKind, JobStatus};
use proptest::prelude::*;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use tempfile::TempDir;

// ============================================================================
// Shared helpers & generators
// ============================================================================

const REPOS: &[&str] = &["acme/api", "acme/payments", "acme/web", "org/core"];
const WORKERS: &[&str] = &["worker-a", "worker-b", "worker-c", "worker-d"];
const COMMITS: &[&str] = &[
    "1111111111111111111111111111111111111111",
    "2222222222222222222222222222222222222222",
    "3333333333333333333333333333333333333333",
    "4444444444444444444444444444444444444444",
    "abcdef0123456789abcdef0123456789abcdef01",
];
const AUDIT_ACTORS: &[&str] = &[
    "alice@acme.dev",
    "bob@acme.dev",
    "github-app[bot]",
    "vpc-runner-01",
    "ci-bot",
];
const AUDIT_ACTIONS: &[&str] = &[
    "webhook.github",
    "job.claim",
    "job.complete",
    "pr.approve",
    "fork.destroy",
    "alarm.ack",
];
const AUDIT_TARGETS: &[&str] = &[
    "acme/api#42",
    "job-0001",
    "fork-main-01",
    "alarm-p99-latency",
    "acme/payments",
];

fn arb_job_kind() -> impl Strategy<Value = JobKind> {
    prop_oneof![
        Just(JobKind::PrProof),
        Just(JobKind::MergeGroupProof),
        Just(JobKind::IncidentRepro),
    ]
}

fn arb_audit_surface() -> impl Strategy<Value = AuditSurface> {
    prop_oneof![
        Just(AuditSurface::Cli),
        Just(AuditSurface::Console),
        Just(AuditSurface::ControlPlane),
        Just(AuditSurface::Mcp),
        Just(AuditSurface::Slack),
    ]
}

fn flip_bit_in_hex(hex_str: &str, byte_idx: usize, bit_idx: u8) -> String {
    let mut bytes = hex::decode(hex_str).expect("valid hex string");
    let pos = byte_idx % bytes.len();
    bytes[pos] ^= 1u8 << (bit_idx % 8);
    hex::encode(bytes)
}

// ============================================================================
// 1. JobQueue Multi-Worker Lease & Retry State Machine MBT
// ============================================================================

#[derive(Debug, Clone)]
enum QueueAction {
    Enqueue {
        repo_idx: usize,
        pr_number: Option<u64>,
        commit_idx: usize,
        kind: JobKind,
        max_attempts: u32,
    },
    Claim {
        worker_idx: usize,
    },
    Complete {
        job_slot: usize,
        with_result: bool,
    },
    Fail {
        job_slot: usize,
        retryable: bool,
    },
    WrongWorkerComplete {
        job_slot: usize,
        intruder_idx: usize,
    },
    WrongWorkerFail {
        job_slot: usize,
        intruder_idx: usize,
    },
    ReclaimStale {
        cutoff_in_future: bool,
        max_attempts: u32,
    },
    ReloadQueue,
}

fn arb_queue_action() -> impl Strategy<Value = QueueAction> {
    prop_oneof![
        4 => (
            0usize..REPOS.len(),
            prop::option::of(1u64..=9999u64),
            0usize..COMMITS.len(),
            arb_job_kind(),
            1u32..=4u32,
        )
            .prop_map(|(repo_idx, pr_number, commit_idx, kind, max_attempts)| {
                QueueAction::Enqueue {
                    repo_idx,
                    pr_number,
                    commit_idx,
                    kind,
                    max_attempts,
                }
            }),
        5 => (0usize..WORKERS.len()).prop_map(|worker_idx| QueueAction::Claim { worker_idx }),
        3 => (0usize..16usize, any::<bool>())
            .prop_map(|(job_slot, with_result)| QueueAction::Complete {
                job_slot,
                with_result,
            }),
        4 => (0usize..16usize, any::<bool>())
            .prop_map(|(job_slot, retryable)| QueueAction::Fail {
                job_slot,
                retryable,
            }),
        2 => (0usize..16usize, 0usize..WORKERS.len()).prop_map(|(job_slot, intruder_idx)| {
            QueueAction::WrongWorkerComplete {
                job_slot,
                intruder_idx,
            }
        }),
        2 => (0usize..16usize, 0usize..WORKERS.len()).prop_map(|(job_slot, intruder_idx)| {
            QueueAction::WrongWorkerFail {
                job_slot,
                intruder_idx,
            }
        }),
        2 => (any::<bool>(), 1u32..=4u32).prop_map(|(cutoff_in_future, max_attempts)| {
            QueueAction::ReclaimStale {
                cutoff_in_future,
                max_attempts,
            }
        }),
        1 => Just(QueueAction::ReloadQueue),
    ]
}

#[derive(Debug, Clone)]
struct OracleJob {
    seq: usize,
    job_id: String,
    kind: JobKind,
    status: JobStatus,
    repo: String,
    pr_number: Option<u64>,
    commit_sha: String,
    payload_json: String,
    worker_id: Option<String>,
    created_at_utc: String,
    attempts: u32,
    max_attempts: u32,
    last_error: Option<String>,
}

#[derive(Debug, Default)]
struct JobQueueOracle {
    jobs: Vec<OracleJob>,
    results: BTreeMap<String, (String, Value)>,
    result_order: Vec<String>,
}

impl JobQueueOracle {
    fn next_claimable_idx(&self) -> Option<usize> {
        self.jobs
            .iter()
            .enumerate()
            .filter(|(_, j)| j.status == JobStatus::Pending)
            .min_by(|(_, a), (_, b)| {
                a.created_at_utc
                    .cmp(&b.created_at_utc)
                    .then_with(|| a.seq.cmp(&b.seq))
            })
            .map(|(idx, _)| idx)
    }

    fn verify_against(&self, queue: &JobQueue) -> Result<(), TestCaseError> {
        let listed = queue.list_jobs(1_000).expect("list_jobs");
        prop_assert_eq!(listed.len(), self.jobs.len());

        // `list_jobs` returns newest-first (ORDER BY seq DESC).
        for (actual, expected) in listed.iter().zip(self.jobs.iter().rev()) {
            prop_assert_eq!(&actual.job_id, &expected.job_id);
            prop_assert_eq!(actual.kind, expected.kind);
            prop_assert_eq!(actual.status, expected.status);
            prop_assert_eq!(&actual.repo, &expected.repo);
            prop_assert_eq!(actual.pr_number, expected.pr_number);
            prop_assert_eq!(&actual.commit_sha, &expected.commit_sha);
            prop_assert_eq!(&actual.payload_json, &expected.payload_json);
            prop_assert_eq!(&actual.worker_id, &expected.worker_id);
            prop_assert_eq!(actual.attempts, expected.attempts);
            prop_assert_eq!(&actual.last_error, &expected.last_error);

            // Structural lease invariants.
            match actual.status {
                JobStatus::Pending => {
                    prop_assert!(actual.worker_id.is_none());
                }
                JobStatus::Running => {
                    prop_assert!(actual.worker_id.is_some());
                    prop_assert!(actual.attempts >= 1);
                }
                JobStatus::Succeeded => {
                    prop_assert!(actual.worker_id.is_some());
                    prop_assert!(actual.attempts >= 1);
                }
                JobStatus::Failed => {
                    prop_assert!(actual.attempts >= 1);
                    prop_assert!(actual.last_error.is_some());
                }
            }

            // Cross-check single-item lookup.
            let fetched = queue
                .get_job(&expected.job_id)
                .expect("get_job")
                .expect("job must exist");
            prop_assert_eq!(fetched.status, expected.status);
            prop_assert_eq!(fetched.attempts, expected.attempts);
            prop_assert_eq!(&fetched.worker_id, &expected.worker_id);
        }

        // Verify persisted job results match oracle.
        let listed_results = queue.list_job_results(1_000).expect("list_job_results");
        prop_assert_eq!(listed_results.len(), self.results.len());
        for (actual, expected_id) in listed_results.iter().zip(self.result_order.iter().rev()) {
            let (exp_worker, exp_summary) = self
                .results
                .get(expected_id)
                .expect("oracle result must exist");
            prop_assert_eq!(&actual.job_id, expected_id);
            prop_assert_eq!(&actual.worker_id, exp_worker);
            prop_assert_eq!(&actual.result_summary, exp_summary);
        }

        Ok(())
    }
}

// ============================================================================
// 2. ActionAuditStore Ed25519 Hash-Chain State Machine MBT
// ============================================================================

#[derive(Debug, Clone)]
enum AuditAction {
    Append {
        surface: AuditSurface,
        actor_idx: usize,
        action_idx: usize,
        target_idx: usize,
        allowed: bool,
        detail_num: u64,
    },
    VerifyChain,
    ListAndCheck {
        limit: usize,
    },
    ReloadStore,
}

fn arb_audit_action() -> impl Strategy<Value = AuditAction> {
    prop_oneof![
        6 => (
            arb_audit_surface(),
            0usize..AUDIT_ACTORS.len(),
            0usize..AUDIT_ACTIONS.len(),
            0usize..AUDIT_TARGETS.len(),
            any::<bool>(),
            0u64..=10_000u64,
        )
            .prop_map(
                |(surface, actor_idx, action_idx, target_idx, allowed, detail_num)| {
                    AuditAction::Append {
                        surface,
                        actor_idx,
                        action_idx,
                        target_idx,
                        allowed,
                        detail_num,
                    }
                }
            ),
        2 => Just(AuditAction::VerifyChain),
        2 => (0usize..=12usize).prop_map(|limit| AuditAction::ListAndCheck { limit }),
        2 => Just(AuditAction::ReloadStore),
    ]
}

#[derive(Debug, Default)]
struct AuditChainOracle {
    entries: Vec<SignedActionAuditEntry>,
}

// ============================================================================
// 3. GitHub Webhook HMAC & Replay-Dedup State Machine MBT
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WebhookEventKind {
    PullRequestOpened,
    PullRequestSynchronize,
    PullRequestReopened,
    PullRequestClosed,
    MergeGroupChecksRequested,
    MergeGroupDestroyed,
    Ping,
}

impl WebhookEventKind {
    fn header_name(self) -> &'static str {
        match self {
            Self::PullRequestOpened
            | Self::PullRequestSynchronize
            | Self::PullRequestReopened
            | Self::PullRequestClosed => "pull_request",
            Self::MergeGroupChecksRequested | Self::MergeGroupDestroyed => "merge_group",
            Self::Ping => "ping",
        }
    }

    fn expected_kind(self) -> Option<JobKind> {
        match self {
            Self::PullRequestOpened | Self::PullRequestSynchronize | Self::PullRequestReopened => {
                Some(JobKind::PrProof)
            }
            Self::MergeGroupChecksRequested => Some(JobKind::MergeGroupProof),
            Self::PullRequestClosed | Self::MergeGroupDestroyed | Self::Ping => None,
        }
    }

    fn build_payload(self, repo: &str, pr_number: u64, head_sha: &str) -> Vec<u8> {
        let val = match self {
            Self::PullRequestOpened => json!({
                "action": "opened",
                "number": pr_number,
                "repository": { "full_name": repo },
                "pull_request": { "number": pr_number, "head": { "sha": head_sha } }
            }),
            Self::PullRequestSynchronize => json!({
                "action": "synchronize",
                "number": pr_number,
                "repository": { "full_name": repo },
                "pull_request": { "number": pr_number, "head": { "sha": head_sha } }
            }),
            Self::PullRequestReopened => json!({
                "action": "reopened",
                "number": pr_number,
                "repository": { "full_name": repo },
                "pull_request": { "number": pr_number, "head": { "sha": head_sha } }
            }),
            Self::PullRequestClosed => json!({
                "action": "closed",
                "number": pr_number,
                "repository": { "full_name": repo },
                "pull_request": { "number": pr_number, "head": { "sha": head_sha } }
            }),
            Self::MergeGroupChecksRequested => json!({
                "action": "checks_requested",
                "repository": { "full_name": repo },
                "merge_group": { "head_sha": head_sha }
            }),
            Self::MergeGroupDestroyed => json!({
                "action": "destroyed",
                "repository": { "full_name": repo },
                "merge_group": { "head_sha": head_sha }
            }),
            Self::Ping => json!({
                "zen": "Non-blocking is better than blocking.",
                "repository": { "full_name": repo }
            }),
        };
        serde_json::to_vec(&val).expect("serialize webhook payload")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SigMode {
    Valid,
    WrongSecret,
    TamperedBody,
    FlippedSigBit(usize, u8),
    MissingPrefix,
    EmptySecret,
}

#[derive(Debug, Clone)]
enum WebhookAction {
    Deliver {
        event: WebhookEventKind,
        delivery_slot: Option<usize>,
        repo_idx: usize,
        pr_number: u64,
        sha_idx: usize,
        sig_mode: SigMode,
    },
    ReloadQueue,
}

fn arb_webhook_event() -> impl Strategy<Value = WebhookEventKind> {
    prop_oneof![
        3 => Just(WebhookEventKind::PullRequestOpened),
        2 => Just(WebhookEventKind::PullRequestSynchronize),
        2 => Just(WebhookEventKind::PullRequestReopened),
        1 => Just(WebhookEventKind::PullRequestClosed),
        3 => Just(WebhookEventKind::MergeGroupChecksRequested),
        1 => Just(WebhookEventKind::MergeGroupDestroyed),
        1 => Just(WebhookEventKind::Ping),
    ]
}

fn arb_sig_mode() -> impl Strategy<Value = SigMode> {
    prop_oneof![
        6 => Just(SigMode::Valid),
        1 => Just(SigMode::WrongSecret),
        1 => Just(SigMode::TamperedBody),
        1 => (0usize..32usize, 0u8..8u8).prop_map(|(b, bit)| SigMode::FlippedSigBit(b, bit)),
        1 => Just(SigMode::MissingPrefix),
        1 => Just(SigMode::EmptySecret),
    ]
}

fn arb_webhook_action() -> impl Strategy<Value = WebhookAction> {
    prop_oneof![
        8 => (
            arb_webhook_event(),
            prop::option::of(0usize..6usize),
            0usize..REPOS.len(),
            1u64..=5000u64,
            0usize..COMMITS.len(),
            arb_sig_mode(),
        )
            .prop_map(
                |(event, delivery_slot, repo_idx, pr_number, sha_idx, sig_mode)| {
                    WebhookAction::Deliver {
                        event,
                        delivery_slot,
                        repo_idx,
                        pr_number,
                        sha_idx,
                        sig_mode,
                    }
                }
            ),
        1 => Just(WebhookAction::ReloadQueue),
    ]
}

#[derive(Debug, Default)]
struct WebhookOracle {
    seen_deliveries: BTreeSet<String>,
    enqueued_jobs: Vec<(JobKind, String, Option<u64>, String)>,
}

// ============================================================================
// Proptest MBT Suites
// ============================================================================

proptest! {
    #![proptest_config(ProptestConfig::with_cases(28))]

    #[test]
    fn mbt_job_queue_multi_worker_lease_retry_state_machine(
        seed in any::<[u8; 32]>(),
        actions in prop::collection::vec(arb_queue_action(), 8..=40),
    ) {
        let dir = TempDir::new().expect("tempdir");
        let db_path = dir.path().join("control-queue.db");
        let mut queue = JobQueue::open(&db_path).expect("open JobQueue WAL");
        prop_assert_eq!(queue.journal_mode().expect("journal_mode"), "wal");

        let signer = ClusterJobSigner::from_seed_bytes(seed);
        let pubkey_hex = signer.public_key_hex();
        let mut oracle = JobQueueOracle::default();

        // Missing job_id must always fail cleanly without mutating state.
        prop_assert!(!queue.complete("job-does-not-exist", "worker-a").expect("missing complete"));
        prop_assert!(matches!(
            queue.fail("job-does-not-exist", "worker-a", "nope", 3),
            Err(ControlError::NotFound(_))
        ));

        for (step_idx, action) in actions.into_iter().enumerate() {
            match action {
                QueueAction::Enqueue {
                    repo_idx,
                    pr_number,
                    commit_idx,
                    kind,
                    max_attempts,
                } => {
                    let repo = REPOS[repo_idx];
                    let commit_sha = COMMITS[commit_idx];
                    let payload = json!({ "step": step_idx, "max_attempts": max_attempts }).to_string();
                    let job = queue
                        .enqueue(kind, repo, pr_number, commit_sha, &payload)
                        .expect("enqueue");

                    prop_assert_eq!(job.status, JobStatus::Pending);
                    prop_assert_eq!(job.attempts, 0);
                    prop_assert!(job.worker_id.is_none());
                    prop_assert!(job.last_error.is_none());

                    let seq = oracle.jobs.len();
                    oracle.jobs.push(OracleJob {
                        seq,
                        job_id: job.job_id,
                        kind,
                        status: JobStatus::Pending,
                        repo: repo.to_string(),
                        pr_number,
                        commit_sha: commit_sha.to_string(),
                        payload_json: payload,
                        worker_id: None,
                        created_at_utc: job.created_at_utc,
                        attempts: 0,
                        max_attempts,
                        last_error: None,
                    });
                }

                QueueAction::Claim { worker_idx } => {
                    let worker_id = WORKERS[worker_idx];
                    let expected_idx = oracle.next_claimable_idx();
                    let claimed = queue.claim_next(worker_id).expect("claim_next");

                    match (claimed, expected_idx) {
                        (None, None) => {}
                        (Some(job), Some(idx)) => {
                            let oj = &mut oracle.jobs[idx];
                            prop_assert_eq!(&job.job_id, &oj.job_id);
                            prop_assert_eq!(job.status, JobStatus::Running);
                            prop_assert_eq!(job.worker_id.as_deref(), Some(worker_id));
                            prop_assert_eq!(job.attempts, oj.attempts + 1);

                            oj.status = JobStatus::Running;
                            oj.worker_id = Some(worker_id.to_string());
                            oj.attempts += 1;

                            // Sign and verify real Ed25519 SignedJobEnvelope for every claimed lease.
                            let env = signer.sign(job).expect("sign job envelope");
                            prop_assert!(verify_job_envelope(&env, &pubkey_hex).expect("verify envelope"));
                        }
                        (actual, expected) => {
                            prop_assert!(
                                false,
                                "claim_next mismatch: actual={:?}, expected_idx={:?}",
                                actual.map(|j| j.job_id),
                                expected
                            );
                        }
                    }
                }

                QueueAction::Complete {
                    job_slot,
                    with_result,
                } => {
                    if oracle.jobs.is_empty() {
                        continue;
                    }
                    let idx = job_slot % oracle.jobs.len();
                    let oj = &mut oracle.jobs[idx];
                    let actor = oj
                        .worker_id
                        .clone()
                        .unwrap_or_else(|| WORKERS[0].to_string());
                    let summary = json!({ "step": step_idx, "ok": true });

                    let completed = if with_result {
                        queue
                            .complete_with_result(&oj.job_id, &actor, Some(&summary))
                            .expect("complete_with_result")
                    } else {
                        queue.complete(&oj.job_id, &actor).expect("complete")
                    };

                    let should_succeed =
                        oj.status == JobStatus::Running && oj.worker_id.as_deref() == Some(&actor);
                    prop_assert_eq!(completed, should_succeed);

                    if should_succeed {
                        oj.status = JobStatus::Succeeded;
                        if with_result {
                            if !oracle.results.contains_key(&oj.job_id) {
                                oracle.result_order.push(oj.job_id.clone());
                            }
                            oracle.results.insert(oj.job_id.clone(), (actor, summary.clone()));
                            let fetched_res = queue
                                .get_job_result(&oj.job_id)
                                .expect("get_job_result")
                                .expect("completed result must be persisted");
                            prop_assert_eq!(fetched_res.result_summary, summary);
                        }
                    }
                }

                QueueAction::Fail {
                    job_slot,
                    retryable,
                } => {
                    if oracle.jobs.is_empty() {
                        continue;
                    }
                    let idx = job_slot % oracle.jobs.len();
                    let oj = &mut oracle.jobs[idx];
                    let actor = oj
                        .worker_id
                        .clone()
                        .unwrap_or_else(|| WORKERS[0].to_string());
                    let effective_max = if retryable { oj.max_attempts } else { 0 };
                    let err_msg = format!("err-step-{step_idx}-retryable-{retryable}");

                    let res = queue.fail(&oj.job_id, &actor, &err_msg, effective_max);
                    let is_valid_owner =
                        oj.status == JobStatus::Running && oj.worker_id.as_deref() == Some(&actor);

                    if is_valid_owner {
                        let next_status = res.expect("owning worker fail must succeed");
                        let expected_status = if oj.attempts < effective_max {
                            JobStatus::Pending
                        } else {
                            JobStatus::Failed
                        };
                        prop_assert_eq!(next_status, expected_status);
                        oj.status = expected_status;
                        oj.worker_id = if expected_status == JobStatus::Pending {
                            None
                        } else {
                            Some(actor)
                        };
                        oj.last_error = Some(err_msg);
                    } else {
                        prop_assert!(matches!(res, Err(ControlError::Unauthorized(_))));
                    }
                }

                QueueAction::WrongWorkerComplete {
                    job_slot,
                    intruder_idx,
                } => {
                    if oracle.jobs.is_empty() {
                        continue;
                    }
                    let idx = job_slot % oracle.jobs.len();
                    let oj = &oracle.jobs[idx];
                    let mut intruder = WORKERS[intruder_idx].to_string();
                    if oj.worker_id.as_deref() == Some(intruder.as_str()) {
                        intruder.push_str("-intruder");
                    }
                    let ok = queue
                        .complete(&oj.job_id, &intruder)
                        .expect("wrong worker complete");
                    prop_assert!(!ok, "non-owning worker must never complete a job");
                }

                QueueAction::WrongWorkerFail {
                    job_slot,
                    intruder_idx,
                } => {
                    if oracle.jobs.is_empty() {
                        continue;
                    }
                    let idx = job_slot % oracle.jobs.len();
                    let oj = &oracle.jobs[idx];
                    let mut intruder = WORKERS[intruder_idx].to_string();
                    if oj.worker_id.as_deref() == Some(intruder.as_str()) {
                        intruder.push_str("-intruder");
                    }
                    let res = queue.fail(&oj.job_id, &intruder, "hijack", 5);
                    prop_assert!(
                        matches!(res, Err(ControlError::Unauthorized(_))),
                        "non-owning worker must get Unauthorized on fail"
                    );
                }

                QueueAction::ReclaimStale {
                    cutoff_in_future,
                    max_attempts,
                } => {
                    let cutoff = if cutoff_in_future {
                        "2099-01-01T00:00:00Z"
                    } else {
                        "2000-01-01T00:00:00Z"
                    };
                    let reclaimed = queue
                        .reclaim_stale_leases(cutoff, max_attempts)
                        .expect("reclaim_stale_leases");

                    let mut expected_reclaimed = 0usize;
                    if cutoff_in_future {
                        for oj in &mut oracle.jobs {
                            if oj.status == JobStatus::Running {
                                expected_reclaimed += 1;
                                if oj.attempts < max_attempts {
                                    oj.status = JobStatus::Pending;
                                    if oj.last_error.is_none() {
                                        oj.last_error = Some(
                                            "reclaimed stale running worker lease for retry"
                                                .to_string(),
                                        );
                                    }
                                } else {
                                    oj.status = JobStatus::Failed;
                                    if oj.last_error.is_none() {
                                        oj.last_error = Some(
                                            "reclaimed stale running worker lease; max_attempts exhausted"
                                                .to_string(),
                                        );
                                    }
                                }
                                oj.worker_id = None;
                            }
                        }
                    }
                    prop_assert_eq!(reclaimed, expected_reclaimed);
                }

                QueueAction::ReloadQueue => {
                    drop(queue);
                    queue = JobQueue::open(&db_path).expect("reopen JobQueue WAL");
                    prop_assert_eq!(queue.journal_mode().expect("journal_mode"), "wal");
                    queue.health_check().expect("health_check after reload");
                }
            }

            oracle.verify_against(&queue)?;
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    #[test]
    fn mbt_action_audit_store_ed25519_hash_chain_state_machine(
        seed in any::<[u8; 32]>(),
        actions in prop::collection::vec(arb_audit_action(), 5..=25),
        tamper_slot in 0usize..32usize,
        tamper_mode in 0u8..7u8,
        sig_byte_idx in 0usize..64usize,
        sig_bit_idx in 0u8..8u8,
    ) {
        let dir = TempDir::new().expect("tempdir");
        let db_path = dir.path().join("action-audit.db");
        let mut store = ActionAuditStore::open(&db_path).expect("open ActionAuditStore WAL");
        prop_assert_eq!(store.journal_mode().expect("journal_mode"), "wal");

        let signer = ReceiptSigner::from_seed_bytes(seed);
        let pubkey_hex = signer.public_key_hex();

        let mut wrong_seed = seed;
        wrong_seed[0] ^= 0xA5;
        let wrong_pubkey_hex = ReceiptSigner::from_seed_bytes(wrong_seed).public_key_hex();

        let mut oracle = AuditChainOracle::default();

        for action in actions {
            match action {
                AuditAction::Append {
                    surface,
                    actor_idx,
                    action_idx,
                    target_idx,
                    allowed,
                    detail_num,
                } => {
                    let actor = AUDIT_ACTORS[actor_idx];
                    let act = AUDIT_ACTIONS[action_idx];
                    let target = AUDIT_TARGETS[target_idx];
                    let detail = json!({ "n": detail_num, "ok": allowed });

                    let entry = store
                        .record_signed_action(&signer, surface, actor, act, target, allowed, &detail)
                        .expect("record_signed_action");

                    let expected_prev = oracle.entries.last().map(|e| e.payload_sha256.clone());
                    prop_assert_eq!(&entry.prev_entry_sha256, &expected_prev);
                    prop_assert_eq!(entry.surface, surface);
                    prop_assert_eq!(&entry.actor, actor);
                    prop_assert_eq!(&entry.action, act);
                    prop_assert_eq!(&entry.target, target);
                    prop_assert_eq!(entry.allowed, allowed);
                    prop_assert!(verify_action_audit_entry(&entry, &pubkey_hex).expect("verify entry"));

                    oracle.entries.push(entry);
                }

                AuditAction::VerifyChain => {
                    prop_assert!(store.verify_chain(&pubkey_hex).expect("verify clean chain"));
                    let wrong_key_ok = store
                        .verify_chain(&wrong_pubkey_hex)
                        .expect("verify with wrong key");
                    prop_assert_eq!(wrong_key_ok, oracle.entries.is_empty());
                }

                AuditAction::ListAndCheck { limit } => {
                    let listed = store.list_entries(limit).expect("list_entries");
                    let expected: Vec<SignedActionAuditEntry> = oracle
                        .entries
                        .iter()
                        .rev()
                        .take(limit)
                        .cloned()
                        .collect();
                    prop_assert_eq!(listed, expected);
                }

                AuditAction::ReloadStore => {
                    drop(store);
                    store = ActionAuditStore::open(&db_path).expect("reopen ActionAuditStore WAL");
                    prop_assert_eq!(store.journal_mode().expect("journal_mode"), "wal");
                    prop_assert!(store.verify_chain(&pubkey_hex).expect("verify after reload"));
                    let all_reloaded = store.list_entries(1_000).expect("list after reload");
                    let expected: Vec<SignedActionAuditEntry> =
                        oracle.entries.iter().rev().cloned().collect();
                    prop_assert_eq!(all_reloaded, expected);
                }
            }
        }

        // Final integrity check before single-row / single-field SQLite tamper injection.
        prop_assert!(store.verify_chain(&pubkey_hex).expect("final clean chain verify"));
        if oracle.entries.is_empty() {
            return Ok(());
        }

        let target_idx = tamper_slot % oracle.entries.len();
        let target_entry = oracle.entries[target_idx].clone();
        drop(store);

        // Mutate the SQLite WAL file directly to simulate storage tampering.
        let conn = Connection::open(&db_path).expect("raw sqlite open");
        match tamper_mode {
            // 0: Tamper `allowed` inside `entry_json`
            0 => {
                let mut tampered = target_entry.clone();
                tampered.allowed = !tampered.allowed;
                let json_str = serde_json::to_string(&tampered).unwrap();
                conn.execute(
                    "UPDATE action_audit_log SET entry_json = ?1 WHERE audit_id = ?2",
                    params![json_str, target_entry.audit_id],
                )
                .expect("tamper entry_json allowed");
            }
            // 1: Tamper `actor` inside `entry_json`
            1 => {
                let mut tampered = target_entry.clone();
                tampered.actor.push_str("-tampered");
                let json_str = serde_json::to_string(&tampered).unwrap();
                conn.execute(
                    "UPDATE action_audit_log SET entry_json = ?1 WHERE audit_id = ?2",
                    params![json_str, target_entry.audit_id],
                )
                .expect("tamper entry_json actor");
            }
            // 2: Flip a single bit in `signature_hex` inside `entry_json`
            2 => {
                let mut tampered = target_entry.clone();
                tampered.signature_hex =
                    flip_bit_in_hex(&tampered.signature_hex, sig_byte_idx, sig_bit_idx);
                let json_str = serde_json::to_string(&tampered).unwrap();
                conn.execute(
                    "UPDATE action_audit_log SET entry_json = ?1 WHERE audit_id = ?2",
                    params![json_str, target_entry.audit_id],
                )
                .expect("tamper signature_hex");
            }
            // 3: Corrupt `prev_entry_sha256` link inside `entry_json`
            3 => {
                let mut tampered = target_entry.clone();
                tampered.prev_entry_sha256 = Some("0".repeat(64));
                let json_str = serde_json::to_string(&tampered).unwrap();
                conn.execute(
                    "UPDATE action_audit_log SET entry_json = ?1 WHERE audit_id = ?2",
                    params![json_str, target_entry.audit_id],
                )
                .expect("tamper prev_entry_sha256");
            }
            // 4: Delete a non-tail row (breaks genesis or successor hash-chain link)
            4 if oracle.entries.len() >= 2 => {
                let del_idx = tamper_slot % (oracle.entries.len() - 1);
                conn.execute(
                    "DELETE FROM action_audit_log WHERE audit_id = ?1",
                    params![oracle.entries[del_idx].audit_id],
                )
                .expect("delete non-tail audit row");
            }
            // 5: Tamper a relational SQLite column without touching `entry_json`
            5 => {
                conn.execute(
                    "UPDATE action_audit_log SET actor = actor || '-evil' WHERE audit_id = ?1",
                    params![target_entry.audit_id],
                )
                .expect("tamper relational actor column");
            }
            // 6 (or fallback when len == 1): Swap two rows' `entry_json` or tamper `detail_json` column
            _ => {
                if oracle.entries.len() >= 2 {
                    let a = &oracle.entries[0];
                    let b = &oracle.entries[oracle.entries.len() - 1];
                    let a_json = serde_json::to_string(a).unwrap();
                    let b_json = serde_json::to_string(b).unwrap();
                    conn.execute(
                        "UPDATE action_audit_log SET entry_json = ?1 WHERE audit_id = ?2",
                        params![b_json, a.audit_id],
                    )
                    .expect("swap a");
                    conn.execute(
                        "UPDATE action_audit_log SET entry_json = ?1 WHERE audit_id = ?2",
                        params![a_json, b.audit_id],
                    )
                    .expect("swap b");
                } else {
                    conn.execute(
                        "UPDATE action_audit_log SET detail_json = '{\"tampered\":true}' WHERE audit_id = ?1",
                        params![target_entry.audit_id],
                    )
                    .expect("tamper detail_json column");
                }
            }
        }
        drop(conn);

        let reopened = ActionAuditStore::open(&db_path).expect("reopen after tamper");
        prop_assert!(
            !reopened.verify_chain(&pubkey_hex).expect("verify tampered chain"),
            "tamper_mode={} on row {} of {} was not detected by verify_chain",
            tamper_mode,
            target_idx,
            oracle.entries.len()
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(28))]

    #[test]
    fn mbt_github_webhook_hmac_and_replay_dedup_state_machine(
        secret in "[a-zA-Z0-9_-]{8,32}",
        actions in prop::collection::vec(arb_webhook_action(), 8..=36),
    ) {
        let dir = TempDir::new().expect("tempdir");
        let db_path = dir.path().join("webhook-queue.db");
        let mut queue = JobQueue::open(&db_path).expect("open JobQueue WAL");
        prop_assert_eq!(queue.journal_mode().expect("journal_mode"), "wal");

        let mut oracle = WebhookOracle::default();
        let secret_bytes = secret.as_bytes();
        let wrong_secret = format!("{secret}-wrong");

        for action in actions {
            match action {
                WebhookAction::Deliver {
                    event,
                    delivery_slot,
                    repo_idx,
                    pr_number,
                    sha_idx,
                    sig_mode,
                } => {
                    let repo = REPOS[repo_idx];
                    let head_sha = COMMITS[sha_idx];
                    let body = event.build_payload(repo, pr_number, head_sha);
                    let valid_sig = compute_github_signature(secret_bytes, &body);

                    let (verify_secret, sig_header, delivered_body): (&[u8], String, Vec<u8>) =
                        match sig_mode {
                            SigMode::Valid => (secret_bytes, valid_sig, body),
                            SigMode::WrongSecret => (
                                secret_bytes,
                                compute_github_signature(wrong_secret.as_bytes(), &body),
                                body,
                            ),
                            SigMode::TamperedBody => {
                                let mut tampered = body;
                                tampered.push(b' ');
                                (secret_bytes, valid_sig, tampered)
                            }
                            SigMode::FlippedSigBit(byte_idx, bit_idx) => {
                                let hex_part = valid_sig.strip_prefix("sha256=").unwrap();
                                let flipped = format!(
                                    "sha256={}",
                                    flip_bit_in_hex(hex_part, byte_idx, bit_idx)
                                );
                                (secret_bytes, flipped, body)
                            }
                            SigMode::MissingPrefix => (
                                secret_bytes,
                                valid_sig.strip_prefix("sha256=").unwrap().to_string(),
                                body,
                            ),
                            SigMode::EmptySecret => (b"", valid_sig, body),
                        };

                    let sig_ok =
                        verify_github_signature(verify_secret, &sig_header, &delivered_body);
                    prop_assert_eq!(
                        sig_ok,
                        sig_mode == SigMode::Valid,
                        "HMAC verification mismatch for sig_mode={:?}",
                        sig_mode
                    );

                    if !sig_ok {
                        // Rejected webhook must never mutate queue state.
                        let jobs = queue.list_jobs(1_000).expect("list_jobs after reject");
                        prop_assert_eq!(jobs.len(), oracle.enqueued_jobs.len());
                        continue;
                    }

                    let delivery_id = delivery_slot.map(|slot| format!("gh-delivery-{slot}"));
                    let outcome = handle_github_webhook_event_with_delivery(
                        &queue,
                        event.header_name(),
                        delivery_id.as_deref(),
                        &delivered_body,
                    )
                    .expect("handle_github_webhook_event_with_delivery");

                    match event.expected_kind() {
                        None => {
                            prop_assert!(matches!(outcome, WebhookIngestOutcome::Ignored));
                        }
                        Some(expected_kind) => {
                            let is_dup = delivery_id
                                .as_ref()
                                .is_some_and(|d| oracle.seen_deliveries.contains(d));
                            if is_dup {
                                prop_assert!(matches!(outcome, WebhookIngestOutcome::Duplicate));
                            } else {
                                let expected_pr = match expected_kind {
                                    JobKind::PrProof => Some(pr_number),
                                    JobKind::MergeGroupProof => None,
                                    JobKind::IncidentRepro => None,
                                };
                                match outcome {
                                    WebhookIngestOutcome::Enqueued(job) => {
                                        prop_assert_eq!(job.kind, expected_kind);
                                        prop_assert_eq!(&job.repo, repo);
                                        prop_assert_eq!(job.pr_number, expected_pr);
                                        prop_assert_eq!(&job.commit_sha, head_sha);
                                        prop_assert_eq!(job.status, JobStatus::Pending);
                                        if let Some(d) = delivery_id {
                                            oracle.seen_deliveries.insert(d);
                                        }
                                        oracle.enqueued_jobs.push((
                                            expected_kind,
                                            repo.to_string(),
                                            expected_pr,
                                            head_sha.to_string(),
                                        ));
                                    }
                                    other => {
                                        prop_assert!(
                                            false,
                                            "expected Enqueued, got {:?}",
                                            other
                                        );
                                    }
                                }
                            }
                        }
                    }

                    // Verify queue contents match oracle after every accepted delivery.
                    let jobs = queue.list_jobs(1_000).expect("list_jobs");
                    prop_assert_eq!(jobs.len(), oracle.enqueued_jobs.len());
                    for (actual, (exp_kind, exp_repo, exp_pr, exp_sha)) in
                        jobs.iter().zip(oracle.enqueued_jobs.iter().rev())
                    {
                        prop_assert_eq!(actual.kind, *exp_kind);
                        prop_assert_eq!(&actual.repo, exp_repo);
                        prop_assert_eq!(actual.pr_number, *exp_pr);
                        prop_assert_eq!(&actual.commit_sha, exp_sha);
                    }
                }

                WebhookAction::ReloadQueue => {
                    drop(queue);
                    queue = JobQueue::open(&db_path).expect("reopen JobQueue WAL");
                    prop_assert_eq!(queue.journal_mode().expect("journal_mode"), "wal");
                    let jobs = queue.list_jobs(1_000).expect("list_jobs after reload");
                    prop_assert_eq!(jobs.len(), oracle.enqueued_jobs.len());
                }
            }
        }
    }
}
