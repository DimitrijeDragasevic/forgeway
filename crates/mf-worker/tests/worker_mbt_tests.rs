//! Model-Based Testing (MBT) suite for `mf-worker`:
//!
//! 1. **`ClusterAgentWorker` Envelope Verification, Replay-Dedup & Resilience State Machine**:
//!    Generates arbitrary sequences of queued job deliveries from a real local HTTP/1.1
//!    control-plane test server (valid signed envelopes, replayed `(job_id, attempts)` leases,
//!    wrong `worker_id`, tampered signature / payload / wrong signing key, validly-signed
//!    expired/future-dated timestamps, transient HTTP 500/503 server errors, and empty-queue
//!    204 polls) and steps `ClusterAgentWorker` tick-by-tick (`poll_and_execute_once`) as well
//!    as end-to-end via `run_daemon_loop`, asserting exact equivalence against an independent
//!    `WorkerDaemonOracle` (executed vs. rejected job sets, zero duplicate execution, persisted
//!    state-store receipts/runs, and recovery across transient errors).
//!
//! 2. **`ManagedServiceProcess` (`ProcessGuard`) Lifecycle & Readiness State Machine**:
//!    Generates arbitrary sequences of real OS subprocess spawns (fast-ready HTTP responder,
//!    slow-ready responder succeeding after 503 warmup, slow-ready responder timing out,
//!    immediate-exit crasher, RAII `drop`, and explicit `shutdown().await`) and verifies
//!    readiness detection, environment scrubbing (parent env stripped, forbidden overrides
//!    blocked, explicit safe vars and `PORT`/`HOME`/`MAKEFAST_FORK_DIR` preserved), and
//!    guaranteed child process termination & reaping (no zombie/leaked processes) against an
//!    independent `ProcessLifecycleOracle`.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::convert::Infallible;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_control::{
    sign_job_envelope, verify_job_envelope, ClusterJobSigner, CompleteJobRequest,
    SignedJobEnvelope, CLUSTER_JOB_ENVELOPE_PAYLOAD_TYPE, MAKEFAST_JOB_ENVELOPE_PREDICATE_V1,
};
use mf_forge_mcp::StateStore;
use mf_gate::{dsse_pae, ReceiptSigner, IN_TOTO_STATEMENT_V1_TYPE};
use mf_protocol::{now_utc_rfc3339, sha256_hex, ControlJob, JobKind, JobStatus, MakefastConfig};
use mf_worker::{
    ClusterAgentWorker, ManagedServiceProcess, ServiceLaunchSpec, WorkerConfig, WorkerError,
};
use proptest::prelude::*;
use serde::Serialize;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

// ===========================================================================
// Shared Helpers
// ===========================================================================

fn make_test_makefast_config(name: &str) -> MakefastConfig {
    MakefastConfig::from_toml_str(&format!(
        r#"
[project]
name = "{name}"
default_branch = "main"
cloud = "aws"

[approval]
mode = "auto"
"#
    ))
    .expect("valid MakefastConfig")
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(LUT[(b >> 4) as usize] as char);
        out.push(LUT[(b & 0x0f) as usize] as char);
    }
    out
}

fn mutate_hex_nibble(hex_str: &str, idx: usize) -> String {
    assert!(!hex_str.is_empty());
    let mut bytes = hex_str.as_bytes().to_vec();
    let pos = idx % bytes.len();
    bytes[pos] = if bytes[pos] == b'0' { b'1' } else { b'0' };
    String::from_utf8(bytes).expect("valid hex")
}

/// Signs a `ControlJob` with an explicit `issued_at_utc` using the exact same canonical
/// DSSE PAE structure as `mf_control::sign_job_envelope`, allowing MBT to produce
/// cryptographically valid signatures over expired or future-skewed timestamps.
fn sign_job_envelope_with_timestamp(
    signer: &ClusterJobSigner,
    job: ControlJob,
    issued_at_utc: &str,
) -> SignedJobEnvelope {
    #[derive(Serialize)]
    struct CanonicalControlJob<'a> {
        job_id: &'a str,
        kind: JobKind,
        status: JobStatus,
        repo: &'a str,
        pr_number: Option<u64>,
        commit_sha: &'a str,
        payload_json: &'a str,
        worker_id: Option<&'a str>,
        created_at_utc: &'a str,
        updated_at_utc: &'a str,
        attempts: u32,
        last_error: Option<&'a str>,
    }

    #[derive(Serialize)]
    struct CanonicalJobEnvelopeSubject<'a> {
        name: &'a str,
        #[serde(rename = "gitCommit")]
        git_commit: &'a str,
        #[serde(rename = "jobDigestSha256")]
        job_digest_sha256: &'a str,
    }

    #[derive(Serialize)]
    struct CanonicalJobEnvelopePredicate<'a> {
        job: CanonicalControlJob<'a>,
        job_digest_sha256: &'a str,
        issued_at_utc: &'a str,
        key_id: &'a str,
    }

    #[derive(Serialize)]
    struct CanonicalJobEnvelopeStatement<'a> {
        #[serde(rename = "_type")]
        statement_type: &'a str,
        subject: CanonicalJobEnvelopeSubject<'a>,
        #[serde(rename = "predicateType")]
        predicate_type: &'a str,
        predicate: CanonicalJobEnvelopePredicate<'a>,
    }

    let key_id = signer.key_id();
    let canonical_job = CanonicalControlJob {
        job_id: &job.job_id,
        kind: job.kind,
        status: job.status,
        repo: &job.repo,
        pr_number: job.pr_number,
        commit_sha: &job.commit_sha,
        payload_json: &job.payload_json,
        worker_id: job.worker_id.as_deref(),
        created_at_utc: &job.created_at_utc,
        updated_at_utc: &job.updated_at_utc,
        attempts: job.attempts,
        last_error: job.last_error.as_deref(),
    };
    let canonical_job_bytes = serde_json::to_vec(&canonical_job).expect("canonical job");
    let job_digest = sha256_hex(&canonical_job_bytes);

    let statement = CanonicalJobEnvelopeStatement {
        statement_type: IN_TOTO_STATEMENT_V1_TYPE,
        subject: CanonicalJobEnvelopeSubject {
            name: &job.repo,
            git_commit: &job.commit_sha,
            job_digest_sha256: &job_digest,
        },
        predicate_type: MAKEFAST_JOB_ENVELOPE_PREDICATE_V1,
        predicate: CanonicalJobEnvelopePredicate {
            job: canonical_job,
            job_digest_sha256: &job_digest,
            issued_at_utc,
            key_id: &key_id,
        },
    };
    let payload_bytes = serde_json::to_vec(&statement).expect("statement bytes");
    let pae = dsse_pae(CLUSTER_JOB_ENVELOPE_PAYLOAD_TYPE, &payload_bytes);
    let raw_sig = signer.receipt_signer().sign_bytes(&pae);

    SignedJobEnvelope {
        job,
        issued_at_utc: issued_at_utc.to_string(),
        key_id,
        signature_hex: bytes_to_hex(&raw_sig),
    }
}

fn make_control_job(
    job_id: String,
    attempts: u32,
    kind: JobKind,
    worker_id: Option<String>,
) -> ControlJob {
    ControlJob {
        job_id,
        kind,
        status: JobStatus::Running,
        repo: "acme/mbt-service".to_string(),
        pr_number: Some(42),
        commit_sha: "abcdef0123456789".to_string(),
        payload_json: json!({
            "triggering_actor": "alice",
            "approving_actor": "bob",
            "environment": "staging",
        })
        .to_string(),
        worker_id,
        created_at_utc: "2026-12-01T12:00:00Z".to_string(),
        updated_at_utc: "2026-12-01T12:00:01Z".to_string(),
        attempts,
        last_error: None,
    }
}

// ===========================================================================
// 1. ClusterAgentWorker Envelope Verification, Replay-Dedup & Resilience MBT
// ===========================================================================

#[derive(Debug, Clone, Copy)]
enum TamperKind {
    FlipSignature,
    MutatePayload,
    WrongSigningKey,
}

#[derive(Debug, Clone, Copy)]
enum TimestampSkew {
    ExpiredPast,
    FutureSkew,
}

#[derive(Debug, Clone)]
enum WorkerAction {
    DeliverValid {
        job_slot: u8,
        attempts: u32,
        kind: JobKind,
    },
    ReplayLastValid,
    DeliverWrongWorker {
        job_slot: u8,
        attempts: u32,
        missing_worker_id: bool,
    },
    DeliverTampered {
        job_slot: u8,
        attempts: u32,
        tamper: TamperKind,
    },
    DeliverExpiredTimestamp {
        job_slot: u8,
        attempts: u32,
        skew: TimestampSkew,
    },
    InjectTransientHttpError {
        status: u16,
    },
    EmptyQueuePoll,
}

fn arb_job_kind() -> impl Strategy<Value = JobKind> {
    prop_oneof![
        Just(JobKind::PrProof),
        Just(JobKind::MergeGroupProof),
        Just(JobKind::IncidentRepro),
    ]
}

fn arb_worker_action() -> impl Strategy<Value = WorkerAction> {
    prop_oneof![
        4 => (0u8..5, 1u32..=3, arb_job_kind()).prop_map(|(job_slot, attempts, kind)| {
            WorkerAction::DeliverValid {
                job_slot,
                attempts,
                kind,
            }
        }),
        3 => Just(WorkerAction::ReplayLastValid),
        2 => (0u8..5, 1u32..=3, any::<bool>()).prop_map(
            |(job_slot, attempts, missing_worker_id)| WorkerAction::DeliverWrongWorker {
                job_slot,
                attempts,
                missing_worker_id,
            }
        ),
        2 => (
            0u8..5,
            1u32..=3,
            prop_oneof![
                Just(TamperKind::FlipSignature),
                Just(TamperKind::MutatePayload),
                Just(TamperKind::WrongSigningKey),
            ],
        )
            .prop_map(|(job_slot, attempts, tamper)| WorkerAction::DeliverTampered {
                job_slot,
                attempts,
                tamper,
            }),
        2 => (
            0u8..5,
            1u32..=3,
            prop_oneof![
                Just(TimestampSkew::ExpiredPast),
                Just(TimestampSkew::FutureSkew),
            ],
        )
            .prop_map(|(job_slot, attempts, skew)| {
                WorkerAction::DeliverExpiredTimestamp {
                    job_slot,
                    attempts,
                    skew,
                }
            }),
        2 => prop_oneof![Just(500u16), Just(503u16)]
            .prop_map(|status| WorkerAction::InjectTransientHttpError { status }),
        1 => Just(WorkerAction::EmptyQueuePoll),
    ]
}

#[derive(Debug, Clone)]
enum MockClaimResponse {
    Envelope(Box<SignedJobEnvelope>),
    Empty,
    HttpError(u16),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ExpectedTickOutcome {
    Empty,
    Executed {
        job_id: String,
    },
    Rejected {
        job_id: String,
        reason_hint: &'static str,
    },
    TransientHttpError {
        status: u16,
    },
}

/// Independent reference model for `ClusterAgentWorker`'s envelope verification,
/// `(job_id, attempts)` replay-deduplication, and transient HTTP error resilience.
#[derive(Debug, Default)]
struct WorkerDaemonOracle {
    executed_leases: HashSet<(String, u32)>,
    executed_jobs: Vec<String>,
    rejected_signature: usize,
    rejected_wrong_worker: usize,
    rejected_replay: usize,
    transient_errors: usize,
    empty_polls: usize,
    last_valid_envelope: Option<SignedJobEnvelope>,
}

impl WorkerDaemonOracle {
    fn total_claimed_envelopes(&self) -> usize {
        self.executed_jobs.len()
            + self.rejected_signature
            + self.rejected_wrong_worker
            + self.rejected_replay
    }

    fn plan_action(
        &mut self,
        action: &WorkerAction,
        worker_id: &str,
        trusted_signer: &ClusterJobSigner,
        rogue_signer: &ClusterJobSigner,
    ) -> (MockClaimResponse, ExpectedTickOutcome) {
        match action {
            WorkerAction::DeliverValid {
                job_slot,
                attempts,
                kind,
            } => {
                let job_id = format!("job-slot-{job_slot}");
                let job = make_control_job(
                    job_id.clone(),
                    *attempts,
                    *kind,
                    Some(worker_id.to_string()),
                );
                let env = sign_job_envelope(trusted_signer, job).expect("sign valid envelope");
                self.last_valid_envelope = Some(env.clone());

                let lease_key = (job_id.clone(), *attempts);
                let expected = if self.executed_leases.insert(lease_key) {
                    self.executed_jobs.push(job_id.clone());
                    ExpectedTickOutcome::Executed { job_id }
                } else {
                    self.rejected_replay += 1;
                    ExpectedTickOutcome::Rejected {
                        job_id,
                        reason_hint: "replayed",
                    }
                };
                (MockClaimResponse::Envelope(Box::new(env)), expected)
            }
            WorkerAction::ReplayLastValid => {
                if let Some(prev) = self.last_valid_envelope.clone() {
                    let job_id = prev.job.job_id.clone();
                    let lease_key = (job_id.clone(), prev.job.attempts);
                    assert!(
                        self.executed_leases.contains(&lease_key),
                        "last_valid_envelope must already be tracked in oracle"
                    );
                    self.rejected_replay += 1;
                    (
                        MockClaimResponse::Envelope(Box::new(prev)),
                        ExpectedTickOutcome::Rejected {
                            job_id,
                            reason_hint: "replayed",
                        },
                    )
                } else {
                    self.empty_polls += 1;
                    (MockClaimResponse::Empty, ExpectedTickOutcome::Empty)
                }
            }
            WorkerAction::DeliverWrongWorker {
                job_slot,
                attempts,
                missing_worker_id,
            } => {
                let job_id = format!("job-slot-{job_slot}");
                let target = if *missing_worker_id {
                    None
                } else {
                    Some("other-worker-99".to_string())
                };
                let job = make_control_job(job_id.clone(), *attempts, JobKind::PrProof, target);
                let env = sign_job_envelope(trusted_signer, job).expect("sign wrong-worker");
                self.rejected_wrong_worker += 1;
                (
                    MockClaimResponse::Envelope(Box::new(env)),
                    ExpectedTickOutcome::Rejected {
                        job_id,
                        reason_hint: "worker_id",
                    },
                )
            }
            WorkerAction::DeliverTampered {
                job_slot,
                attempts,
                tamper,
            } => {
                let job_id = format!("job-slot-{job_slot}");
                let job = make_control_job(
                    job_id.clone(),
                    *attempts,
                    JobKind::PrProof,
                    Some(worker_id.to_string()),
                );
                let mut env = match tamper {
                    TamperKind::WrongSigningKey => {
                        sign_job_envelope(rogue_signer, job).expect("sign rogue")
                    }
                    _ => sign_job_envelope(trusted_signer, job).expect("sign trusted"),
                };
                match tamper {
                    TamperKind::FlipSignature => {
                        env.signature_hex = mutate_hex_nibble(&env.signature_hex, 11);
                    }
                    TamperKind::MutatePayload => {
                        env.job.payload_json.push(' ');
                    }
                    TamperKind::WrongSigningKey => {}
                }
                self.rejected_signature += 1;
                (
                    MockClaimResponse::Envelope(Box::new(env)),
                    ExpectedTickOutcome::Rejected {
                        job_id,
                        reason_hint: "signature",
                    },
                )
            }
            WorkerAction::DeliverExpiredTimestamp {
                job_slot,
                attempts,
                skew,
            } => {
                let job_id = format!("job-slot-{job_slot}");
                let job = make_control_job(
                    job_id.clone(),
                    *attempts,
                    JobKind::PrProof,
                    Some(worker_id.to_string()),
                );
                let ts = match skew {
                    TimestampSkew::ExpiredPast => "2020-01-01T00:00:00Z",
                    TimestampSkew::FutureSkew => "2099-01-01T00:00:00Z",
                };
                let env = sign_job_envelope_with_timestamp(trusted_signer, job, ts);
                self.rejected_signature += 1;
                (
                    MockClaimResponse::Envelope(Box::new(env)),
                    ExpectedTickOutcome::Rejected {
                        job_id,
                        reason_hint: "signature",
                    },
                )
            }
            WorkerAction::InjectTransientHttpError { status } => {
                self.transient_errors += 1;
                (
                    MockClaimResponse::HttpError(*status),
                    ExpectedTickOutcome::TransientHttpError { status: *status },
                )
            }
            WorkerAction::EmptyQueuePoll => {
                self.empty_polls += 1;
                (MockClaimResponse::Empty, ExpectedTickOutcome::Empty)
            }
        }
    }
}

struct MockControlPlaneState {
    scripted_claims: VecDeque<MockClaimResponse>,
    completed_jobs: Vec<String>,
    claim_requests: usize,
}

async fn start_scripted_control_plane(
    responses: Vec<MockClaimResponse>,
) -> (
    String,
    Arc<Mutex<MockControlPlaneState>>,
    tokio::task::JoinHandle<()>,
) {
    let state = Arc::new(Mutex::new(MockControlPlaneState {
        scripted_claims: VecDeque::from(responses),
        completed_jobs: Vec::new(),
        claim_requests: 0,
    }));

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind scripted control plane");
    let addr = listener.local_addr().expect("local addr");
    let srv_state = Arc::clone(&state);

    let handle = tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let st = Arc::clone(&srv_state);
            tokio::spawn(async move {
                let io = TokioIo::new(tcp);
                let svc = service_fn(move |req: Request<Incoming>| {
                    let st = Arc::clone(&st);
                    async move {
                        let path = req.uri().path().to_string();
                        let body_bytes = req
                            .into_body()
                            .collect()
                            .await
                            .map(|c| c.to_bytes())
                            .unwrap_or_default();

                        if path == "/api/v1/jobs/complete" {
                            let parsed: CompleteJobRequest = serde_json::from_slice(&body_bytes)
                                .expect("valid CompleteJobRequest");
                            st.lock()
                                .expect("lock state")
                                .completed_jobs
                                .push(parsed.job_id.clone());
                            let resp_json = json!({
                                "job_id": parsed.job_id,
                                "worker_id": parsed.worker_id,
                                "completed": true
                            })
                            .to_string();
                            return Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "application/json")
                                    .body(Full::new(Bytes::from(resp_json)))
                                    .unwrap(),
                            );
                        }

                        if path == "/api/v1/jobs/claim" {
                            let next = {
                                let mut guard = st.lock().expect("lock state");
                                guard.claim_requests += 1;
                                guard
                                    .scripted_claims
                                    .pop_front()
                                    .unwrap_or(MockClaimResponse::Empty)
                            };
                            return match next {
                                MockClaimResponse::Envelope(env) => {
                                    let body = serde_json::to_vec(&env).expect("serialize env");
                                    Ok(Response::builder()
                                        .status(StatusCode::OK)
                                        .header("content-type", "application/json")
                                        .body(Full::new(Bytes::from(body)))
                                        .unwrap())
                                }
                                MockClaimResponse::Empty => Ok(Response::builder()
                                    .status(StatusCode::NO_CONTENT)
                                    .body(Full::new(Bytes::new()))
                                    .unwrap()),
                                MockClaimResponse::HttpError(code) => Ok(Response::builder()
                                    .status(
                                        StatusCode::from_u16(code)
                                            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                                    )
                                    .body(Full::new(Bytes::from_static(
                                        b"transient control-plane error",
                                    )))
                                    .unwrap()),
                            };
                        }

                        Ok(Response::builder()
                            .status(StatusCode::NOT_FOUND)
                            .body(Full::new(Bytes::new()))
                            .unwrap())
                    }
                });
                let _ = http1::Builder::new().serve_connection(io, svc).await;
            });
        }
    });

    (format!("http://{addr}"), state, handle)
}

#[test]
fn sanity_custom_timestamp_signer_matches_verify_job_envelope() {
    let signer = ClusterJobSigner::from_seed_bytes([0x33; 32]);
    let job = make_control_job(
        "job-sanity".to_string(),
        1,
        JobKind::PrProof,
        Some("wk-sanity".to_string()),
    );
    let fresh = sign_job_envelope_with_timestamp(&signer, job.clone(), &now_utc_rfc3339());
    assert!(
        verify_job_envelope(&fresh, &signer.public_key_hex()).expect("verify fresh"),
        "custom-timestamp helper must produce strictly valid Ed25519 PAE signatures"
    );

    let expired = sign_job_envelope_with_timestamp(&signer, job, "2020-01-01T00:00:00Z");
    assert!(
        !verify_job_envelope(&expired, &signer.public_key_hex()).expect("verify expired"),
        "expired timestamp must fail freshness check even with valid Ed25519 signature"
    );
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 16,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn mbt_cluster_agent_worker_envelope_dedup_and_resilience_matches_oracle(
        trusted_seed in any::<[u8; 32]>(),
        rogue_seed in any::<[u8; 32]>(),
        actions in proptest::collection::vec(arb_worker_action(), 5..=14),
    ) {
        prop_assume!(trusted_seed != rogue_seed);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");

        rt.block_on(async {
            let trusted_signer = ClusterJobSigner::from_seed_bytes(trusted_seed);
            let rogue_signer = ClusterJobSigner::from_seed_bytes(rogue_seed);
            let worker_id = "wk-mbt-agent";

            let mut oracle = WorkerDaemonOracle::default();
            let mut scripted_responses = Vec::with_capacity(actions.len());
            let mut expected_outcomes = Vec::with_capacity(actions.len());

            for action in &actions {
                let (resp, exp) =
                    oracle.plan_action(action, worker_id, &trusted_signer, &rogue_signer);
                scripted_responses.push(resp);
                expected_outcomes.push(exp);
            }

            let (origin, cp_state, srv_handle) =
                start_scripted_control_plane(scripted_responses).await;

            let tmp = TempDir::new().expect("tempdir");
            let state_store = Arc::new(StateStore::open_in_memory().expect("in-memory store"));
            let worker = ClusterAgentWorker::new(
                WorkerConfig {
                    worker_id: worker_id.to_string(),
                    control_plane_origin: origin,
                    agent_bearer_token: "mbt-bearer-token".to_string(),
                    pinned_control_plane_pubkey_hex: trusted_signer.public_key_hex(),
                    work_root: tmp.path().join("wk-mbt"),
                    makefast_config: make_test_makefast_config("mbt-worker"),
                },
                ReceiptSigner::from_seed_bytes([0x5a; 32]),
                Arc::clone(&state_store),
            )
            .expect("construct worker");

            let mut executed_so_far = 0usize;
            for (step, expected) in expected_outcomes.iter().enumerate() {
                let res = worker.poll_and_execute_once().await;
                match expected {
                    ExpectedTickOutcome::Empty => {
                        let out = res.expect("empty poll must succeed");
                        assert!(out.is_none(), "step {step}: expected None on empty queue");
                    }
                    ExpectedTickOutcome::Executed { job_id } => {
                        let out = res
                            .expect("valid envelope poll must succeed")
                            .expect("valid envelope must return outcome");
                        assert_eq!(&out.job_id, job_id, "step {step}: job_id mismatch");
                        assert!(out.envelope_verified, "step {step}: expected verified=true");
                        assert!(out.succeeded, "step {step}: expected succeeded=true");
                        assert!(out.decision.is_some(), "step {step}: expected gate decision");
                        assert!(out.receipt_id.is_some(), "step {step}: expected receipt_id");
                        executed_so_far += 1;
                    }
                    ExpectedTickOutcome::Rejected {
                        job_id,
                        reason_hint,
                    } => {
                        let out = res
                            .expect("rejected envelope must return Ok(Some(rejected)), not Err")
                            .expect("rejected envelope must return outcome");
                        assert_eq!(&out.job_id, job_id, "step {step}: rejected job_id mismatch");
                        assert!(
                            !out.envelope_verified,
                            "step {step}: rejected envelope must have envelope_verified=false"
                        );
                        assert!(
                            !out.succeeded,
                            "step {step}: rejected envelope must have succeeded=false"
                        );
                        assert!(out.decision.is_none(), "step {step}: rejected must have no decision");
                        assert!(out.receipt_id.is_none(), "step {step}: rejected must have no receipt");
                        assert!(
                            out.detail.to_ascii_lowercase().contains(reason_hint),
                            "step {step}: expected detail `{}` to contain `{reason_hint}`",
                            out.detail
                        );
                    }
                    ExpectedTickOutcome::TransientHttpError { status } => {
                        let err = res.expect_err("transient HTTP error must return Err");
                        match err {
                            WorkerError::HttpStatus { status: got, .. } => {
                                assert_eq!(
                                    got, *status,
                                    "step {step}: expected HTTP status {status}, got {got}"
                                );
                            }
                            other => panic!(
                                "step {step}: expected WorkerError::HttpStatus({status}), got {other:?}"
                            ),
                        }
                    }
                }

                // Step-level invariant: persisted runs/receipts and control-plane completions
                // must ALWAYS match oracle's executed count (zero leakage on rejection or error).
                let completed_now = cp_state.lock().expect("lock").completed_jobs.len();
                assert_eq!(
                    completed_now, executed_so_far,
                    "step {step}: completed jobs diverged from oracle"
                );
                assert_eq!(
                    state_store.list_proof_runs(1000).expect("list runs").len(),
                    executed_so_far,
                    "step {step}: proof_runs count diverged from oracle"
                );
                assert_eq!(
                    state_store.list_receipts(1000).expect("list receipts").len(),
                    executed_so_far,
                    "step {step}: receipts count diverged from oracle"
                );
            }

            // Final end-of-sequence invariant check against WorkerDaemonOracle.
            let final_completed = cp_state.lock().expect("lock").completed_jobs.clone();
            assert_eq!(
                final_completed, oracle.executed_jobs,
                "exact executed job sequence must match WorkerDaemonOracle"
            );
            assert_eq!(
                state_store.list_proof_runs(1000).expect("list runs").len(),
                oracle.executed_jobs.len()
            );
            assert_eq!(
                state_store.list_receipts(1000).expect("list receipts").len(),
                oracle.executed_jobs.len()
            );

            srv_handle.abort();
        });
    }

    #[test]
    fn mbt_cluster_agent_worker_daemon_loop_survives_faults_and_matches_oracle(
        actions in proptest::collection::vec(arb_worker_action(), 4..=10),
    ) {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");

        rt.block_on(async {
            let trusted_signer = ClusterJobSigner::from_seed_bytes([0x12; 32]);
            let rogue_signer = ClusterJobSigner::from_seed_bytes([0x34; 32]);
            let worker_id = "wk-mbt-loop";

            let mut oracle = WorkerDaemonOracle::default();
            let mut scripted_responses = Vec::with_capacity(actions.len());
            for action in &actions {
                let (resp, _exp) =
                    oracle.plan_action(action, worker_id, &trusted_signer, &rogue_signer);
                scripted_responses.push(resp);
            }
            let total_scripted = scripted_responses.len();

            let (origin, cp_state, srv_handle) =
                start_scripted_control_plane(scripted_responses).await;

            let tmp = TempDir::new().expect("tempdir");
            let state_store = Arc::new(StateStore::open_in_memory().expect("in-memory store"));
            let worker = Arc::new(
                ClusterAgentWorker::new(
                    WorkerConfig {
                        worker_id: worker_id.to_string(),
                        control_plane_origin: origin,
                        agent_bearer_token: "mbt-loop-token".to_string(),
                        pinned_control_plane_pubkey_hex: trusted_signer.public_key_hex(),
                        work_root: tmp.path().join("wk-mbt-loop"),
                        makefast_config: make_test_makefast_config("mbt-loop"),
                    },
                    ReceiptSigner::from_seed_bytes([0x6b; 32]),
                    Arc::clone(&state_store),
                )
                .expect("construct worker"),
            );

            let (tx, rx) = watch::channel(false);
            let worker_bg = Arc::clone(&worker);
            let loop_task = tokio::spawn(async move {
                worker_bg
                    .run_daemon_loop(Duration::from_millis(2), rx)
                    .await
            });

            // Wait until the daemon has drained all scripted responses plus at least one idle poll.
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if cp_state.lock().expect("lock").claim_requests > total_scripted {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let _ = tx.send(true);

            let processed = loop_task
                .await
                .expect("join daemon loop")
                .expect("daemon loop must survive transient errors and exit cleanly");

            assert_eq!(
                processed,
                oracle.total_claimed_envelopes(),
                "daemon_loop processed count must equal total claimed (valid + rejected) envelopes"
            );
            let completed = cp_state.lock().expect("lock").completed_jobs.clone();
            assert_eq!(
                completed, oracle.executed_jobs,
                "daemon_loop completed jobs must match WorkerDaemonOracle with zero duplicates"
            );
            assert_eq!(
                state_store.list_proof_runs(1000).expect("list runs").len(),
                oracle.executed_jobs.len()
            );
            assert_eq!(
                state_store.list_receipts(1000).expect("list receipts").len(),
                oracle.executed_jobs.len()
            );

            srv_handle.abort();
        });
    }
}

// ===========================================================================
// 2. ManagedServiceProcess (ProcessGuard) Lifecycle & Readiness MBT
// ===========================================================================

/// Ignored child process fixture spawned as a real OS subprocess by the
/// `ManagedServiceProcess` MBT suite via `std::env::current_exe()`.
#[tokio::test]
#[ignore = "child process fixture invoked by ProcessGuard MBT"]
async fn mbt_process_guard_child_fixture() {
    let mode = std::env::var("MF_MBT_MODE").unwrap_or_else(|_| "fast_ready".to_string());
    if mode == "crash_immediate" {
        let code: i32 = std::env::var("MF_MBT_EXIT_CODE")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(1);
        std::process::exit(code);
    }

    let port: u16 = std::env::var("PORT")
        .expect("PORT injected by ManagedServiceProcess")
        .parse()
        .expect("valid port");
    let health_path =
        std::env::var("MF_MBT_HEALTH_PATH").unwrap_or_else(|_| "/healthz".to_string());
    let warmup_ms: u64 = std::env::var("MF_MBT_WARMUP_MS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);

    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .expect("mbt child bind loopback");
    let started = Instant::now();
    let health_path = Arc::new(health_path);
    let probe_hits = Arc::new(AtomicUsize::new(0));

    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let io = TokioIo::new(stream);
        let hp = Arc::clone(&health_path);
        let hits = Arc::clone(&probe_hits);
        tokio::spawn(async move {
            let svc = service_fn(move |req: Request<Incoming>| {
                let hp = Arc::clone(&hp);
                let hits = Arc::clone(&hits);
                async move {
                    if req.uri().path() != hp.as_str() {
                        return Ok::<_, Infallible>(
                            Response::builder()
                                .status(StatusCode::NOT_FOUND)
                                .body(Full::new(Bytes::new()))
                                .unwrap(),
                        );
                    }

                    let hit_num = hits.fetch_add(1, Ordering::SeqCst) + 1;
                    if warmup_ms > 0 && started.elapsed() < Duration::from_millis(warmup_ms) {
                        return Ok::<_, Infallible>(
                            Response::builder()
                                .status(StatusCode::SERVICE_UNAVAILABLE)
                                .body(Full::new(Bytes::from_static(b"warming up")))
                                .unwrap(),
                        );
                    }

                    let payload = json!({
                        "ready": true,
                        "pid": std::process::id(),
                        "probe_hits": hit_num,
                        "cargo_pkg_leaked": std::env::var_os("CARGO_PKG_NAME").is_some(),
                        "ld_preload_leaked": std::env::var_os("LD_PRELOAD").is_some(),
                        "dyld_insert_leaked": std::env::var_os("DYLD_INSERT_LIBRARIES").is_some(),
                        "bash_env_leaked": std::env::var_os("BASH_ENV").is_some(),
                        "node_options_leaked": std::env::var_os("NODE_OPTIONS").is_some(),
                        "explicit_token": std::env::var("MF_MBT_CUSTOM_TOKEN").unwrap_or_default(),
                        "port_env": std::env::var("PORT").unwrap_or_default(),
                        "home_env": std::env::var("HOME").unwrap_or_default(),
                        "fork_dir_env": std::env::var("MAKEFAST_FORK_DIR").unwrap_or_default(),
                    });
                    Ok::<_, Infallible>(
                        Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "application/json")
                            .body(Full::new(Bytes::from(payload.to_string())))
                            .unwrap(),
                    )
                }
            });
            let _ = http1::Builder::new().serve_connection(io, svc).await;
        });
    }
}

#[derive(Debug, Clone)]
enum ProcessAction {
    SpawnFastReady {
        health_path_raw: &'static str,
        custom_token: String,
        inject_forbidden_env: bool,
    },
    SpawnSlowReadySuccess {
        warmup_ms: u64,
        custom_token: String,
    },
    SpawnSlowReadyTimeout,
    SpawnCrashImmediate {
        exit_code: u8,
    },
    DropActiveGuard {
        slot_seed: usize,
    },
    ShutdownActiveGuard {
        slot_seed: usize,
    },
}

fn arb_process_action() -> impl Strategy<Value = ProcessAction> {
    prop_oneof![
        4 => (
            prop_oneof![Just("/readyz"), Just("healthz"), Just("  "), Just("/live")],
            "[a-zA-Z0-9_-]{3,16}",
            any::<bool>(),
        )
            .prop_map(|(health_path_raw, custom_token, inject_forbidden_env)| {
                ProcessAction::SpawnFastReady {
                    health_path_raw,
                    custom_token,
                    inject_forbidden_env,
                }
            }),
        2 => (45u64..=100, "[a-zA-Z0-9_-]{3,16}").prop_map(|(warmup_ms, custom_token)| {
            ProcessAction::SpawnSlowReadySuccess {
                warmup_ms,
                custom_token,
            }
        }),
        1 => Just(ProcessAction::SpawnSlowReadyTimeout),
        2 => (1u8..=9).prop_map(|exit_code| ProcessAction::SpawnCrashImmediate { exit_code }),
        3 => (0usize..16).prop_map(|slot_seed| ProcessAction::DropActiveGuard { slot_seed }),
        2 => (0usize..16).prop_map(|slot_seed| ProcessAction::ShutdownActiveGuard { slot_seed }),
    ]
}

fn expected_normalized_health_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "/healthz".to_string()
    } else if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProcessState {
    Alive,
    Terminated,
}

/// Independent reference model tracking every spawned `ManagedServiceProcess` child
/// across its lifecycle (alive, dropped/reaped, or explicitly shut down).
#[derive(Debug, Default)]
struct ProcessLifecycleOracle {
    processes: BTreeMap<u32, (u16, ProcessState)>,
    total_spawned_ready: usize,
    total_timeouts: usize,
    total_early_exits: usize,
}

impl ProcessLifecycleOracle {
    fn record_ready(&mut self, pid: u32, port: u16) {
        self.processes.insert(pid, (port, ProcessState::Alive));
        self.total_spawned_ready += 1;
    }

    fn record_terminated(&mut self, pid: u32) {
        if let Some(entry) = self.processes.get_mut(&pid) {
            entry.1 = ProcessState::Terminated;
        }
    }

    fn alive_count(&self) -> usize {
        self.processes
            .values()
            .filter(|(_, state)| *state == ProcessState::Alive)
            .count()
    }
}

async fn reserve_free_loopback_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let port = listener.local_addr().expect("ephemeral addr").port();
    drop(listener);
    port
}

async fn fetch_child_health_json(port: u16, health_path: &str) -> Value {
    let stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect to ready child");
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .expect("http1 handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let req = Request::builder()
        .method("GET")
        .uri(health_path)
        .header("host", format!("127.0.0.1:{port}"))
        .header("connection", "close")
        .body(Full::new(Bytes::new()))
        .expect("build health req");
    let resp = sender.send_request(req).await.expect("send health req");
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp
        .into_body()
        .collect()
        .await
        .expect("read health body")
        .to_bytes();
    serde_json::from_slice(&body).expect("valid health json")
}

#[cfg(unix)]
fn is_pid_reaped(pid: u32) -> bool {
    let Ok(raw_pid) = libc::pid_t::try_from(pid) else {
        return true;
    };
    // SAFETY: `kill(pid, 0)` performs existence check without sending a signal.
    // A zombie still returns 0 until reaped; `-1` with `ESRCH` proves termination + reaping.
    let rc = unsafe { libc::kill(raw_pid, 0) };
    if rc == 0 {
        return false;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

#[cfg(not(unix))]
fn is_pid_reaped(_pid: u32) -> bool {
    true
}

async fn assert_process_terminated_and_reaped(pid: u32, port: u16) {
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut port_closed = false;
    let mut pid_reaped = false;
    while Instant::now() < deadline {
        if !port_closed && TcpStream::connect(("127.0.0.1", port)).await.is_err() {
            port_closed = true;
        }
        if !pid_reaped && is_pid_reaped(pid) {
            pid_reaped = true;
        }
        if port_closed && pid_reaped {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        port_closed,
        "child pid={pid} must release loopback port {port} after drop/shutdown"
    );
    assert!(
        pid_reaped,
        "child pid={pid} must be terminated and reaped (no zombie/leaked process)"
    );
}

fn assert_child_env_scrubbed(
    body_json: &Value,
    expected_port: u16,
    expected_token: &str,
    expected_working_dir: &Path,
) {
    assert_eq!(body_json["ready"], true);
    assert_eq!(
        body_json["cargo_pkg_leaked"], false,
        "parent CARGO_PKG_NAME must be scrubbed from child env"
    );
    assert_eq!(
        body_json["ld_preload_leaked"], false,
        "LD_PRELOAD override must be blocked"
    );
    assert_eq!(
        body_json["dyld_insert_leaked"], false,
        "DYLD_INSERT_LIBRARIES override must be blocked"
    );
    assert_eq!(
        body_json["bash_env_leaked"], false,
        "BASH_ENV override must be blocked"
    );
    assert_eq!(
        body_json["node_options_leaked"], false,
        "NODE_OPTIONS override must be blocked"
    );
    assert_eq!(body_json["explicit_token"], expected_token);
    assert_eq!(body_json["port_env"], expected_port.to_string());
    assert_eq!(
        body_json["fork_dir_env"],
        expected_working_dir.to_string_lossy().as_ref(),
        "MAKEFAST_FORK_DIR must remain pinned to working_dir"
    );
    assert_eq!(
        body_json["home_env"],
        expected_working_dir.to_string_lossy().as_ref(),
        "HOME must remain pinned to working_dir"
    );
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 12,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn mbt_process_guard_lifecycle_readiness_and_scrubbing_matches_oracle(
        actions in proptest::collection::vec(arb_process_action(), 3..=6),
    ) {
        // Parent `cargo test` process always has CARGO_PKG_NAME set; child must never see it.
        prop_assert!(std::env::var_os("CARGO_PKG_NAME").is_some());

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");

        rt.block_on(async {
            let tmp = TempDir::new().expect("tempdir");
            let working_dir = tmp.path().to_path_buf();
            let current_bin = std::env::current_exe().expect("current test binary");
            let bin_str = current_bin.to_string_lossy().into_owned();
            let base_args = [
                "mbt_process_guard_child_fixture",
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ];

            let mut oracle = ProcessLifecycleOracle::default();
            let mut active_guards: Vec<ManagedServiceProcess> = Vec::new();

            for action in &actions {
                match action {
                    ProcessAction::SpawnFastReady {
                        health_path_raw,
                        custom_token,
                        inject_forbidden_env,
                    } => {
                        let port = reserve_free_loopback_port().await;
                        let normalized_path = expected_normalized_health_path(health_path_raw);
                        let mut spec = ServiceLaunchSpec::command(
                            "mbt-fast",
                            &bin_str,
                            base_args,
                            &working_dir,
                            port,
                            *health_path_raw,
                        )
                        .with_env("MF_MBT_MODE", "fast_ready")
                        .with_env("MF_MBT_HEALTH_PATH", &normalized_path)
                        .with_env("MF_MBT_CUSTOM_TOKEN", custom_token)
                        .with_readiness_timeout(Duration::from_secs(4))
                        .with_poll_interval(Duration::from_millis(15));

                        if *inject_forbidden_env {
                            spec = spec
                                .with_env("LD_PRELOAD", "/tmp/evil.so")
                                .with_env("DYLD_INSERT_LIBRARIES", "/tmp/evil.dylib")
                                .with_env("BASH_ENV", "/tmp/evil.sh")
                                .with_env("NODE_OPTIONS", "--require=/tmp/evil.js")
                                .with_env("HOME", "/tmp/hijack-home")
                                .with_env("MAKEFAST_FORK_DIR", "/tmp/hijack-fork");
                        }

                        let guard = ManagedServiceProcess::spawn_and_wait_ready(spec)
                            .await
                            .expect("fast-ready child must become healthy");
                        let pid = guard.pid().expect("spawned child must expose PID");
                        assert_eq!(guard.port(), port);
                        assert_eq!(guard.health_path(), normalized_path);

                        let health = fetch_child_health_json(port, &normalized_path).await;
                        assert_child_env_scrubbed(&health, port, custom_token, &working_dir);

                        oracle.record_ready(pid, port);
                        active_guards.push(guard);
                    }
                    ProcessAction::SpawnSlowReadySuccess {
                        warmup_ms,
                        custom_token,
                    } => {
                        let port = reserve_free_loopback_port().await;
                        let spec = ServiceLaunchSpec::command(
                            "mbt-slow-ok",
                            &bin_str,
                            base_args,
                            &working_dir,
                            port,
                            "/readyz",
                        )
                        .with_env("MF_MBT_MODE", "slow_ready")
                        .with_env("MF_MBT_HEALTH_PATH", "/readyz")
                        .with_env("MF_MBT_WARMUP_MS", warmup_ms.to_string())
                        .with_env("MF_MBT_CUSTOM_TOKEN", custom_token)
                        .with_env("LD_PRELOAD", "/tmp/evil.so")
                        .with_readiness_timeout(Duration::from_secs(4))
                        .with_poll_interval(Duration::from_millis(15));

                        let guard = ManagedServiceProcess::spawn_and_wait_ready(spec)
                            .await
                            .expect("slow-ready child within timeout must become healthy");
                        let pid = guard.pid().expect("slow-ready child must expose PID");
                        let health = fetch_child_health_json(port, "/readyz").await;
                        assert_child_env_scrubbed(&health, port, custom_token, &working_dir);

                        oracle.record_ready(pid, port);
                        active_guards.push(guard);
                    }
                    ProcessAction::SpawnSlowReadyTimeout => {
                        let port = reserve_free_loopback_port().await;
                        let spec = ServiceLaunchSpec::command(
                            "mbt-slow-timeout",
                            &bin_str,
                            base_args,
                            &working_dir,
                            port,
                            "/readyz",
                        )
                        .with_env("MF_MBT_MODE", "slow_ready")
                        .with_env("MF_MBT_HEALTH_PATH", "/readyz")
                        .with_env("MF_MBT_WARMUP_MS", "5000")
                        .with_readiness_timeout(Duration::from_millis(90))
                        .with_poll_interval(Duration::from_millis(15));

                        let err = ManagedServiceProcess::spawn_and_wait_ready(spec)
                            .await
                            .expect_err("slow-ready exceeding timeout must fail");
                        assert!(
                            matches!(err, WorkerError::HealthCheckTimeout { .. }),
                            "expected HealthCheckTimeout, got {err:?}"
                        );
                        oracle.total_timeouts += 1;

                        // Child must have been killed & cleaned up on readiness timeout.
                        let deadline = Instant::now() + Duration::from_secs(2);
                        let mut port_closed = false;
                        while Instant::now() < deadline {
                            if TcpStream::connect(("127.0.0.1", port)).await.is_err() {
                                port_closed = true;
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(15)).await;
                        }
                        assert!(
                            port_closed,
                            "timed-out child must be terminated and release port {port}"
                        );
                    }
                    ProcessAction::SpawnCrashImmediate { exit_code } => {
                        let port = reserve_free_loopback_port().await;
                        let spec = ServiceLaunchSpec::command(
                            "mbt-crash",
                            &bin_str,
                            base_args,
                            &working_dir,
                            port,
                            "/healthz",
                        )
                        .with_env("MF_MBT_MODE", "crash_immediate")
                        .with_env("MF_MBT_EXIT_CODE", exit_code.to_string())
                        .with_readiness_timeout(Duration::from_secs(3))
                        .with_poll_interval(Duration::from_millis(15));

                        let err = ManagedServiceProcess::spawn_and_wait_ready(spec)
                            .await
                            .expect_err("crashing child must return ProcessExitedEarly");
                        assert!(
                            matches!(err, WorkerError::ProcessExitedEarly { .. }),
                            "expected ProcessExitedEarly, got {err:?}"
                        );
                        oracle.total_early_exits += 1;
                    }
                    ProcessAction::DropActiveGuard { slot_seed } => {
                        if !active_guards.is_empty() {
                            let idx = *slot_seed % active_guards.len();
                            let guard = active_guards.remove(idx);
                            let pid = guard.pid().expect("active guard must have PID");
                            let port = guard.port();
                            drop(guard);
                            oracle.record_terminated(pid);
                            assert_process_terminated_and_reaped(pid, port).await;
                        }
                    }
                    ProcessAction::ShutdownActiveGuard { slot_seed } => {
                        if !active_guards.is_empty() {
                            let idx = *slot_seed % active_guards.len();
                            let mut guard = active_guards.remove(idx);
                            let pid = guard.pid().expect("active guard must have PID");
                            let port = guard.port();
                            guard.shutdown().await.expect("explicit shutdown");
                            assert!(
                                guard.pid().is_none(),
                                "pid() must be None immediately after shutdown()"
                            );
                            oracle.record_terminated(pid);
                            assert_process_terminated_and_reaped(pid, port).await;
                        }
                    }
                }

                // Step-level invariant: active guard count must match oracle's alive count.
                assert_eq!(
                    active_guards.len(),
                    oracle.alive_count(),
                    "active_guards count must match ProcessLifecycleOracle"
                );
            }

            // Final cleanup: drop all remaining active guards and verify zero leaked/zombie PIDs.
            let remaining: Vec<(u32, u16)> = active_guards
                .iter()
                .map(|g| (g.pid().expect("remaining pid"), g.port()))
                .collect();
            drop(active_guards);
            for (pid, port) in remaining {
                oracle.record_terminated(pid);
                assert_process_terminated_and_reaped(pid, port).await;
            }
            assert_eq!(oracle.alive_count(), 0);
        });
    }
}
