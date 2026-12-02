//! Comprehensive unit and live HTTP/SSE integration test suite for `mf-control`.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::{Arc, Barrier};
use std::time::Duration;

use bytes::Bytes;
use chrono::{Duration as ChronoDuration, Utc};
use http::{header, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use mf_control::{
    compute_github_signature, handle_github_webhook_event, mint_eddsa_oidc_jwt, sign_job_envelope,
    verify_github_signature, verify_job_envelope, AuditListResponse, ClaimJobRequest,
    ClusterJobSigner, CompleteJobRequest, CompleteJobResponse, ControlError, ControlPlaneConfig,
    ControlPlaneServer, ControlStateResponse, JobQueue, JobsListResponse, OidcConfig,
    OidcTokenClaims, SignedJobEnvelope,
};
use mf_forge_mcp::StateStore;
use mf_gate::{sign_receipt, ReceiptSigner};
use mf_protocol::{
    ApprovalMode, ControlEvent, ForkHandle, GateAction, GateDecision, JobKind, JobStatus,
    ProofBundleInput, ProofRunSummary, ProtocolError, RiskLevel, StorageBackendKind,
};
use serde_json::json;

#[test]
fn control_error_converts_into_protocol_error() {
    let invalid = ControlError::InvalidInput("bad payload".to_string());
    let proto: ProtocolError = invalid.into();
    assert!(matches!(proto, ProtocolError::Operation(msg) if msg.contains("bad payload")));

    let json_err: serde_json::Error =
        serde_json::from_str::<serde_json::Value>("{bad").unwrap_err();
    let proto_ser: ProtocolError = ControlError::Json(json_err).into();
    assert!(matches!(proto_ser, ProtocolError::Serialization(_)));
}

#[test]
fn sqlite_wal_queue_atomic_concurrent_claiming_has_zero_duplicates() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("control_jobs.db");
    let queue = Arc::new(JobQueue::open(&db_path).expect("open wal queue"));
    assert_eq!(queue.journal_mode().expect("journal mode"), "wal");

    let total_jobs = 24usize;
    for idx in 0..total_jobs {
        queue
            .enqueue(
                JobKind::PrProof,
                "acme/checkout",
                Some((idx + 1) as u64),
                &format!("commit-{idx:04}"),
                &json!({ "seq": idx }).to_string(),
            )
            .expect("enqueue");
    }

    let worker_threads = 8usize;
    let barrier = Arc::new(Barrier::new(worker_threads));
    let mut handles = Vec::with_capacity(worker_threads);

    for w in 0..worker_threads {
        let q = Arc::clone(&queue);
        let b = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            let worker_id = format!("vpc-worker-{w}");
            b.wait();
            let mut claimed_ids = Vec::new();
            while let Some(job) = q.claim_next(&worker_id).expect("claim_next") {
                assert_eq!(job.status, JobStatus::Running);
                assert_eq!(job.worker_id.as_deref(), Some(worker_id.as_str()));
                assert_eq!(job.attempts, 1);
                claimed_ids.push((job.job_id, worker_id.clone()));
            }
            claimed_ids
        }));
    }

    let mut seen = HashSet::new();
    let mut pairs = Vec::new();
    for h in handles {
        for (job_id, worker_id) in h.join().expect("worker join") {
            assert!(
                seen.insert(job_id.clone()),
                "duplicate claim detected for {job_id}"
            );
            pairs.push((job_id, worker_id));
        }
    }
    assert_eq!(seen.len(), total_jobs);

    // Wrong worker cannot complete another worker's leased job; rightful owner succeeds.
    let (sample_job_id, rightful_worker) = &pairs[0];
    assert!(
        !queue
            .complete(sample_job_id, "impostor-worker")
            .expect("wrong worker complete"),
        "wrong worker must not complete leased job"
    );
    assert!(
        queue
            .complete(sample_job_id, rightful_worker)
            .expect("rightful worker complete"),
        "owning worker must complete job"
    );
    // Completing a second time returns false idempotently.
    assert!(!queue.complete(sample_job_id, rightful_worker).unwrap());
}

#[test]
fn retry_backoff_max_attempts_and_stale_lease_reclamation() {
    let queue = JobQueue::open_in_memory().expect("in-memory queue");
    let enqueued = queue
        .enqueue(
            JobKind::IncidentRepro,
            "acme/payments",
            None,
            "deadbeef1234",
            r#"{"incident_id":"inc-42"}"#,
        )
        .expect("enqueue");

    // Attempt 1 fails with max_attempts = 2 -> returns to Pending for retry.
    let claim1 = queue
        .claim_next("worker-a")
        .expect("claim 1")
        .expect("some job");
    assert_eq!(claim1.job_id, enqueued.job_id);
    assert_eq!(claim1.attempts, 1);

    let after_fail1 = queue
        .fail(&claim1.job_id, "worker-a", "transient runner crash", 2)
        .expect("fail 1");
    assert_eq!(after_fail1, JobStatus::Pending);

    // Attempt 2 fails with max_attempts = 2 -> transitions to terminal Failed.
    let claim2 = queue
        .claim_next("worker-b")
        .expect("claim 2")
        .expect("some job");
    assert_eq!(claim2.attempts, 2);
    assert_eq!(claim2.worker_id.as_deref(), Some("worker-b"));

    let after_fail2 = queue
        .fail(&claim2.job_id, "worker-b", "deterministic failure", 2)
        .expect("fail 2");
    assert_eq!(after_fail2, JobStatus::Failed);
    assert!(queue.claim_next("worker-c").expect("no pending").is_none());

    // Stale lease recovery: enqueue two jobs, claim both, then reclaim with a future cutoff.
    let retryable_stale = queue
        .enqueue(JobKind::PrProof, "acme/payments", Some(7), "sha-7", "{}")
        .unwrap();
    let exhausted_stale = queue
        .enqueue(JobKind::PrProof, "acme/payments", Some(8), "sha-8", "{}")
        .unwrap();

    let c_retry = queue.claim_next("crashed-worker-1").unwrap().unwrap();
    let c_exhaust = queue.claim_next("crashed-worker-2").unwrap().unwrap();
    assert_eq!(c_retry.job_id, retryable_stale.job_id);
    assert_eq!(c_exhaust.job_id, exhausted_stale.job_id);

    let future_cutoff = (Utc::now() + ChronoDuration::seconds(30)).to_rfc3339();
    // With max_attempts = 2, both have attempts == 1 < 2, so both return to Pending.
    let reclaimed_count = queue.reclaim_stale_leases(&future_cutoff, 2).unwrap();
    assert_eq!(reclaimed_count, 2);

    // Reclaim again after second claim with max_attempts = 2 -> attempts == 2 >= 2 -> Failed!
    let re_claimed_1 = queue.claim_next("worker-recover-1").unwrap().unwrap();
    assert_eq!(re_claimed_1.attempts, 2);
    assert!(queue
        .complete(&re_claimed_1.job_id, "worker-recover-1")
        .unwrap());

    let re_claimed_2 = queue.claim_next("crashed-again").unwrap().unwrap();
    assert_eq!(re_claimed_2.attempts, 2);
    let future_cutoff_2 = (Utc::now() + ChronoDuration::seconds(60)).to_rfc3339();
    let reclaimed_exhausted = queue.reclaim_stale_leases(&future_cutoff_2, 2).unwrap();
    assert_eq!(reclaimed_exhausted, 1);

    let final_state = queue.get_job(&re_claimed_2.job_id).unwrap().unwrap();
    assert_eq!(final_state.status, JobStatus::Failed);
}

#[test]
fn ed25519_signed_job_envelope_verifies_and_rejects_all_tampering() {
    let seed = [0x42u8; 32];
    let signer = ClusterJobSigner::from_seed_bytes(seed);
    let wrong_signer = ClusterJobSigner::generate();
    let receipt_signer = ReceiptSigner::from_seed_bytes(seed);

    let queue = JobQueue::open_in_memory().unwrap();
    let queued = queue
        .enqueue(
            JobKind::PrProof,
            "acme/core",
            Some(99),
            "cafebabe0001",
            r#"{"action":"synchronize"}"#,
        )
        .unwrap();
    let leased = queue.claim_next("vpc-agent-01").unwrap().unwrap();
    assert_eq!(leased.job_id, queued.job_id);

    // Works with both ClusterJobSigner and ReceiptSigner.
    let env = sign_job_envelope(&signer, leased.clone()).expect("sign envelope");
    let env_from_rcpt = sign_job_envelope(&receipt_signer, leased).expect("sign via ReceiptSigner");
    assert_eq!(env.key_id, env_from_rcpt.key_id);
    assert_eq!(env.signature_hex.len(), 128);

    assert!(verify_job_envelope(&env, &signer.public_key_hex()).expect("verify valid"));
    assert!(
        !verify_job_envelope(&env, &wrong_signer.public_key_hex()).expect("reject wrong pubkey")
    );

    // Tamper commit_sha
    let mut bad_commit = env.clone();
    bad_commit.job.commit_sha = "evilcommit9999".to_string();
    assert!(!verify_job_envelope(&bad_commit, &signer.public_key_hex()).unwrap());

    // Tamper payload_json
    let mut bad_payload = env.clone();
    bad_payload.job.payload_json = r#"{"cmd":"rm -rf /"}"#.to_string();
    assert!(!verify_job_envelope(&bad_payload, &signer.public_key_hex()).unwrap());

    // Tamper worker_id
    let mut bad_worker = env.clone();
    bad_worker.job.worker_id = Some("hijacked-worker".to_string());
    assert!(!verify_job_envelope(&bad_worker, &signer.public_key_hex()).unwrap());

    // Tamper issued_at_utc
    let mut bad_time = env.clone();
    bad_time.issued_at_utc = "2099-01-01T00:00:00Z".to_string();
    assert!(!verify_job_envelope(&bad_time, &signer.public_key_hex()).unwrap());

    // Tamper key_id
    let mut bad_keyid = env.clone();
    bad_keyid.key_id = "mf-ed25519-0000000000000000".to_string();
    assert!(!verify_job_envelope(&bad_keyid, &signer.public_key_hex()).unwrap());

    // Tamper signature_hex
    let mut bad_sig = env.clone();
    bad_sig.signature_hex = "00".repeat(64);
    assert!(!verify_job_envelope(&bad_sig, &signer.public_key_hex()).unwrap());

    // Malformed public_key_hex -> Err
    assert!(verify_job_envelope(&env, "not-hex!!").is_err());
    assert!(verify_job_envelope(&env, "deadbeef").is_err());
}

#[test]
fn github_webhook_hmac_and_event_filtering() {
    let secret = b"whsec_super_secret_key";
    let pr_body = br#"{"action":"synchronize","number":42,"repository":{"full_name":"acme/api"},"pull_request":{"head":{"sha":"abc12345"}}}"#;
    let valid_sig = compute_github_signature(secret, pr_body);

    assert!(verify_github_signature(secret, &valid_sig, pr_body));
    assert!(!verify_github_signature(
        b"wrong_secret",
        &valid_sig,
        pr_body
    ));
    assert!(!verify_github_signature(secret, "sha256=deadbeef", pr_body));
    assert!(!verify_github_signature(secret, &valid_sig[7..], pr_body));
    assert!(!verify_github_signature(b"", &valid_sig, pr_body));

    let queue = JobQueue::open_in_memory().unwrap();
    let pr_job = handle_github_webhook_event(&queue, "pull_request", pr_body)
        .unwrap()
        .expect("should enqueue PrProof");
    assert_eq!(pr_job.kind, JobKind::PrProof);
    assert_eq!(pr_job.repo, "acme/api");
    assert_eq!(pr_job.pr_number, Some(42));
    assert_eq!(pr_job.commit_sha, "abc12345");

    let mg_body = br#"{"action":"checks_requested","repository":{"full_name":"acme/api"},"merge_group":{"head_sha":"mg998877"}}"#;
    let mg_job = handle_github_webhook_event(&queue, "merge_group", mg_body)
        .unwrap()
        .expect("should enqueue MergeGroupProof");
    assert_eq!(mg_job.kind, JobKind::MergeGroupProof);
    assert_eq!(mg_job.pr_number, None);
    assert_eq!(mg_job.commit_sha, "mg998877");

    // Non-actionable events return Ok(None)
    let closed_pr = br#"{"action":"closed","number":42,"repository":{"full_name":"acme/api"},"pull_request":{"head":{"sha":"abc12345"}}}"#;
    assert!(
        handle_github_webhook_event(&queue, "pull_request", closed_pr)
            .unwrap()
            .is_none()
    );
    assert!(
        handle_github_webhook_event(&queue, "ping", br#"{"zen":"keep it fast"}"#)
            .unwrap()
            .is_none()
    );

    assert_eq!(queue.list_jobs(10).unwrap().len(), 2);
}

#[tokio::test]
async fn live_http_control_plane_webhook_signed_claim_complete_state_and_sse() {
    let queue = Arc::new(JobQueue::open_in_memory().expect("queue"));
    let state_store = Arc::new(StateStore::open_in_memory().expect("state store"));
    let job_signer = Arc::new(ClusterJobSigner::from_seed_bytes([0x11u8; 32]));
    let receipt_signer = ReceiptSigner::from_seed_bytes([0x22u8; 32]);

    // Seed StateStore with a fork, proof run, and DSSE receipt for `/api/v1/state` verification.
    state_store
        .upsert_fork(&ForkHandle {
            fork_id: "fork-live-1".to_string(),
            created_at_utc: "2026-11-27T12:00:00Z".to_string(),
            source_dir: "/srv/golden".to_string(),
            fork_dir: "/srv/forks/fork-live-1".to_string(),
            backend_used: StorageBackendKind::ApfsClone,
            duration_ms: 14,
            physical_delta_bytes: 0,
            logical_bytes: 1_048_576,
            db_port: Some(15432),
            virtual_time_offset_sec: 0,
            network_sealed: true,
            egress_stub_endpoint: Some("http://127.0.0.1:19000".to_string()),
            masking: None,
        })
        .unwrap();

    let sample_decision = GateDecision {
        effective_mode: ApprovalMode::Ask,
        computed_risk: RiskLevel::Low,
        checks_passed: true,
        distinct_approver_satisfied: true,
        action: GateAction::AutoMergeAllowed,
        reasons: vec!["all checks green".to_string()],
    };
    let sample_receipt = sign_receipt(
        &receipt_signer,
        &ProofBundleInput {
            repo: "acme/service".to_string(),
            pr_number: Some(12),
            base_commit: "1111aaaa".to_string(),
            candidate_commit: "2222bbbb".to_string(),
            change_category: None,
            environment: Some("staging".to_string()),
            triggering_actor: "dev".to_string(),
            approving_actor: Some("reviewer".to_string()),
            tri_fork: None,
            browser: None,
            iac: None,
            sql_lint: None,
            external_signals: Vec::new(),
        },
        sample_decision.clone(),
    )
    .unwrap();
    state_store.save_receipt(&sample_receipt).unwrap();
    state_store
        .record_proof_run(&ProofRunSummary {
            run_id: "run-live-1".to_string(),
            created_at_utc: "2026-11-27T12:01:00Z".to_string(),
            repo: "acme/service".to_string(),
            pr_number: Some(12),
            candidate_commit: "2222bbbb".to_string(),
            decision: sample_decision,
            receipt_id: Some(sample_receipt.receipt_id.clone()),
        })
        .unwrap();

    let webhook_secret = b"whsec_integration_test_secret".to_vec();
    let bearer_token = "mf_agent_tok_secret_987654".to_string();

    let server = Arc::new(ControlPlaneServer::new(
        Arc::clone(&queue),
        Arc::clone(&state_store),
        Arc::clone(&job_signer),
        ControlPlaneConfig {
            webhook_secret: Some(webhook_secret.clone()),
            agent_bearer_token: Some(bearer_token.clone()),
        },
    ));

    let bind_addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let handle = Arc::clone(&server)
        .start_http_server(bind_addr)
        .await
        .expect("start http server");
    let addr = handle.local_addr();
    let base_url = format!("http://{addr}");

    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();

    // 1. GET /healthz -> 200 OK
    let health_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base_url}/healthz"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(health_resp.status(), StatusCode::OK);

    // 2. Open a live streaming SSE subscriber BEFORE firing webhooks & claims!
    let sse_live_req = Request::builder()
        .method(Method::GET)
        .uri(format!("{base_url}/api/v1/events"))
        .header(header::AUTHORIZATION, format!("Bearer {bearer_token}"))
        .body(Full::new(Bytes::new()))
        .unwrap();
    let sse_live_resp = client.request(sse_live_req).await.unwrap();
    assert_eq!(sse_live_resp.status(), StatusCode::OK);
    assert_eq!(
        sse_live_resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/event-stream")
    );
    let mut sse_body = sse_live_resp.into_body();

    // 3. POST /webhooks/github with invalid signature -> 401 Unauthorized
    let pr_payload = json!({
        "action": "synchronize",
        "number": 77,
        "repository": { "full_name": "acme/service" },
        "pull_request": { "head": { "sha": "pr77headsha" } }
    })
    .to_string();

    let bad_wh_resp = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base_url}/webhooks/github"))
                .header("X-GitHub-Event", "pull_request")
                .header(
                    "X-Hub-Signature-256",
                    "sha256=0000000000000000000000000000000000000000000000000000000000000000",
                )
                .body(Full::new(Bytes::from(pr_payload.clone())))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_wh_resp.status(), StatusCode::UNAUTHORIZED);

    // 4. POST /webhooks/github with valid `pull_request` `synchronize` -> 202 Accepted
    let pr_sig = compute_github_signature(&webhook_secret, pr_payload.as_bytes());
    let good_pr_resp = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base_url}/webhooks/github"))
                .header("X-GitHub-Event", "pull_request")
                .header("X-Hub-Signature-256", pr_sig)
                .body(Full::new(Bytes::from(pr_payload)))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(good_pr_resp.status(), StatusCode::ACCEPTED);

    // 5. POST /webhooks/github with valid `merge_group` `checks_requested` -> 202 Accepted
    let mg_payload = json!({
        "action": "checks_requested",
        "repository": { "full_name": "acme/service" },
        "merge_group": { "head_sha": "mg88headsha" }
    })
    .to_string();
    let mg_sig = compute_github_signature(&webhook_secret, mg_payload.as_bytes());
    let good_mg_resp = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base_url}/webhooks/github"))
                .header("X-GitHub-Event", "merge_group")
                .header("X-Hub-Signature-256", mg_sig)
                .body(Full::new(Bytes::from(mg_payload)))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(good_mg_resp.status(), StatusCode::ACCEPTED);

    // 6. POST /webhooks/github with valid `ping` -> 200 OK (ignored)
    let ping_payload = r#"{"zen":"ship with proof"}"#;
    let ping_sig = compute_github_signature(&webhook_secret, ping_payload.as_bytes());
    let ping_resp = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base_url}/webhooks/github"))
                .header("X-GitHub-Event", "ping")
                .header("X-Hub-Signature-256", ping_sig)
                .body(Full::new(Bytes::from_static(ping_payload.as_bytes())))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ping_resp.status(), StatusCode::OK);

    // 7. POST /api/v1/jobs/claim without/wrong bearer token -> 401 Unauthorized
    let unauth_claim = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base_url}/api/v1/jobs/claim"))
                .header(header::AUTHORIZATION, "Bearer wrong_token")
                .body(Full::new(Bytes::from(
                    serde_json::to_vec(&ClaimJobRequest {
                        worker_id: "vpc-runner-1".to_string(),
                    })
                    .unwrap(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_claim.status(), StatusCode::UNAUTHORIZED);

    // 8. POST /api/v1/jobs/claim with valid bearer token -> claims PR job + MergeGroup job, then 204
    let mut claimed_envelopes = Vec::new();
    for _ in 0..2 {
        let claim_resp = client
            .request(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("{base_url}/api/v1/jobs/claim"))
                    .header(header::AUTHORIZATION, format!("Bearer {bearer_token}"))
                    .body(Full::new(Bytes::from(
                        serde_json::to_vec(&ClaimJobRequest {
                            worker_id: "vpc-runner-1".to_string(),
                        })
                        .unwrap(),
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(claim_resp.status(), StatusCode::OK);
        let body_bytes = claim_resp.into_body().collect().await.unwrap().to_bytes();
        let envelope: SignedJobEnvelope = serde_json::from_slice(&body_bytes).unwrap();
        assert!(verify_job_envelope(&envelope, &job_signer.public_key_hex())
            .expect("VPC worker verifies job envelope"));
        claimed_envelopes.push(envelope);
    }
    assert_eq!(claimed_envelopes[0].job.kind, JobKind::PrProof);
    assert_eq!(claimed_envelopes[1].job.kind, JobKind::MergeGroupProof);

    // Third claim when queue is empty -> 204 No Content
    let empty_claim = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base_url}/api/v1/jobs/claim"))
                .header(header::AUTHORIZATION, format!("Bearer {bearer_token}"))
                .body(Full::new(Bytes::from(
                    serde_json::to_vec(&ClaimJobRequest {
                        worker_id: "vpc-runner-1".to_string(),
                    })
                    .unwrap(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(empty_claim.status(), StatusCode::NO_CONTENT);

    // 9. POST /api/v1/jobs/complete -> marks first job complete
    let complete_resp = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base_url}/api/v1/jobs/complete"))
                .header(header::AUTHORIZATION, format!("Bearer {bearer_token}"))
                .body(Full::new(Bytes::from(
                    serde_json::to_vec(&CompleteJobRequest {
                        job_id: claimed_envelopes[0].job.job_id.clone(),
                        worker_id: "vpc-runner-1".to_string(),
                    })
                    .unwrap(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(complete_resp.status(), StatusCode::OK);
    let complete_body: CompleteJobResponse = serde_json::from_slice(
        &complete_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert!(complete_body.completed);

    // 10. GET /api/v1/jobs & GET /api/v1/state
    let jobs_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base_url}/api/v1/jobs"))
                .header(header::AUTHORIZATION, format!("Bearer {bearer_token}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(jobs_resp.status(), StatusCode::OK);
    let jobs_list: JobsListResponse =
        serde_json::from_slice(&jobs_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(jobs_list.jobs.len(), 2);

    let state_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base_url}/api/v1/state"))
                .header(header::AUTHORIZATION, format!("Bearer {bearer_token}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(state_resp.status(), StatusCode::OK);
    let state_snap: ControlStateResponse =
        serde_json::from_slice(&state_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(state_snap.active_forks.len(), 1);
    assert_eq!(state_snap.proof_runs.len(), 1);
    assert_eq!(state_snap.audit_receipts.len(), 1);

    // 11. Verify live SSE stream received all 5 real-time events (2 enqueued + 2 claimed + 1 completed)
    let mut sse_accumulated = String::new();
    while count_sse_events(&sse_accumulated) < 5 {
        let frame_res = tokio::time::timeout(Duration::from_secs(3), sse_body.frame())
            .await
            .expect("live SSE frame timeout")
            .expect("SSE stream ended prematurely")
            .expect("SSE frame error");
        if let Ok(data) = frame_res.into_data() {
            sse_accumulated.push_str(std::str::from_utf8(&data).unwrap());
        }
    }
    let live_events = parse_sse_events(&sse_accumulated);
    assert_eq!(live_events.len(), 5);
    assert_eq!(live_events[0].event_type, "job.enqueued");
    assert_eq!(live_events[1].event_type, "job.enqueued");
    assert_eq!(live_events[2].event_type, "job.claimed");
    assert_eq!(live_events[3].event_type, "job.claimed");
    assert_eq!(live_events[4].event_type, "job.completed");
    drop(sse_body);

    // 12. Verify deterministic `?once=true` SSE replay flushes buffered events and closes cleanly
    let sse_once_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base_url}/api/v1/events?once=true"))
                .header(header::AUTHORIZATION, format!("Bearer {bearer_token}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sse_once_resp.status(), StatusCode::OK);
    let once_bytes =
        tokio::time::timeout(Duration::from_secs(3), sse_once_resp.into_body().collect())
            .await
            .expect("once=true should close cleanly")
            .unwrap()
            .to_bytes();
    let replayed = parse_sse_events(std::str::from_utf8(&once_bytes).unwrap());
    assert_eq!(replayed.len(), 5);
    assert_eq!(replayed[0].seq, 1);
    assert_eq!(replayed[4].seq, 5);

    // 13. Verify >16 MiB POST payload is rejected by `http_body_util::Limited`
    let oversized = Bytes::from(vec![b'x'; 16 * 1024 * 1024 + 1024]);
    let oversized_resp = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base_url}/api/v1/jobs/claim"))
                .header(header::AUTHORIZATION, format!("Bearer {bearer_token}"))
                .body(Full::new(oversized))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(oversized_resp.status(), StatusCode::PAYLOAD_TOO_LARGE);

    handle.shutdown().await;
}

#[tokio::test]
async fn control_plane_refuses_startup_without_secrets_unless_insecure_no_auth_and_authenticates_read_routes(
) {
    let queue = Arc::new(JobQueue::open_in_memory().expect("queue"));
    let state_store = Arc::new(StateStore::open_in_memory().expect("state store"));
    let job_signer = Arc::new(ClusterJobSigner::from_seed_bytes([0x31u8; 32]));
    let bind_addr: SocketAddr = "127.0.0.1:0".parse().unwrap();

    // 1. Refuse startup when `webhook_secret` or `agent_bearer_token` is missing, empty, or whitespace.
    for bad_cfg in [
        ControlPlaneConfig {
            webhook_secret: None,
            agent_bearer_token: None,
        },
        ControlPlaneConfig {
            webhook_secret: None,
            agent_bearer_token: Some("agent-tok".to_string()),
        },
        ControlPlaneConfig {
            webhook_secret: Some(b"wh-sec".to_vec()),
            agent_bearer_token: None,
        },
        ControlPlaneConfig {
            webhook_secret: Some(Vec::new()),
            agent_bearer_token: Some("agent-tok".to_string()),
        },
        ControlPlaneConfig {
            webhook_secret: Some(b"   ".to_vec()),
            agent_bearer_token: Some("agent-tok".to_string()),
        },
        ControlPlaneConfig {
            webhook_secret: Some(b"wh-sec".to_vec()),
            agent_bearer_token: Some("   ".to_string()),
        },
    ] {
        let srv = Arc::new(ControlPlaneServer::new(
            Arc::clone(&queue),
            Arc::clone(&state_store),
            Arc::clone(&job_signer),
            bad_cfg,
        ));
        let err = srv
            .start_http_server(bind_addr)
            .await
            .expect_err("must refuse startup without both non-empty secrets");
        assert!(matches!(err, ControlError::InvalidInput(_)));
    }

    // Explicit `.with_insecure_no_auth(true)` opt-in allows local unauthenticated startup.
    let insecure_srv = Arc::new(
        ControlPlaneServer::new(
            Arc::clone(&queue),
            Arc::clone(&state_store),
            Arc::clone(&job_signer),
            ControlPlaneConfig::default(),
        )
        .with_insecure_no_auth(true),
    );
    let insecure_handle = insecure_srv
        .start_http_server(bind_addr)
        .await
        .expect("with_insecure_no_auth(true) should start");
    insecure_handle.shutdown().await;

    // 2. With secrets configured, `/api/v1/jobs`, `/api/v1/state`, `/api/v1/events`, and `/api/v1/audit`
    //    must reject anonymous and wrong-token requests with `401 Unauthorized` and accept valid Bearer auth!
    let agent_token = "strict-agent-bearer-2026".to_string();
    let idp_signer = ReceiptSigner::from_seed_bytes([0x32u8; 32]);
    let oidc_cfg = OidcConfig::eddsa(
        "https://idp.makefast.internal",
        "makefast-cp",
        idp_signer.public_key_hex(),
    );

    let secure_srv = Arc::new(
        ControlPlaneServer::new(
            Arc::clone(&queue),
            Arc::clone(&state_store),
            Arc::clone(&job_signer),
            ControlPlaneConfig {
                webhook_secret: Some(b"strict-wh-secret-2026".to_vec()),
                agent_bearer_token: Some(agent_token.clone()),
            },
        )
        .with_oidc_config(oidc_cfg),
    );
    secure_srv.publish_event("test.ping", "ping event", json!({ "ok": true }));
    let secure_handle = secure_srv
        .start_http_server(bind_addr)
        .await
        .expect("start secure control plane");
    let base_url = format!("http://{}", secure_handle.local_addr());
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();

    for route in [
        "/api/v1/jobs",
        "/api/v1/state",
        "/api/v1/events",
        "/api/v1/events?once=true",
        "/api/v1/audit",
    ] {
        let anon_resp = client
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!("{base_url}{route}"))
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            anon_resp.status(),
            StatusCode::UNAUTHORIZED,
            "anonymous GET {route} must return 401 Unauthorized"
        );

        let wrong_resp = client
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!("{base_url}{route}"))
                    .header(header::AUTHORIZATION, "Bearer wrong-token")
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            wrong_resp.status(),
            StatusCode::UNAUTHORIZED,
            "wrong Bearer token on GET {route} must return 401 Unauthorized"
        );
    }

    // Valid `agent_bearer_token` succeeds on `/api/v1/jobs`, `/api/v1/state`, and `/api/v1/events`!
    for route in ["/api/v1/jobs", "/api/v1/state", "/api/v1/events?once=true"] {
        let ok_resp = client
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!("{base_url}{route}"))
                    .header(header::AUTHORIZATION, format!("Bearer {agent_token}"))
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            ok_resp.status(),
            StatusCode::OK,
            "valid agent bearer token on GET {route} must return 200 OK"
        );
    }

    // Valid OIDC JWT ALSO authenticates `/api/v1/jobs`, `/api/v1/state`, `/api/v1/events?once=true`, and `/api/v1/audit`!
    let now = Utc::now().timestamp();
    let valid_oidc_jwt = mint_eddsa_oidc_jwt(
        &idp_signer,
        &OidcTokenClaims {
            iss: "https://idp.makefast.internal".to_string(),
            sub: "operator@acme.io".to_string(),
            aud: json!("makefast-cp"),
            exp: now + 300,
            iat: Some(now),
            nbf: None,
            email: Some("operator@acme.io".to_string()),
            roles: vec!["admin".to_string()],
        },
    )
    .unwrap();
    for route in [
        "/api/v1/jobs",
        "/api/v1/state",
        "/api/v1/events?once=true",
        "/api/v1/audit",
    ] {
        let oidc_resp = client
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!("{base_url}{route}"))
                    .header(header::AUTHORIZATION, format!("Bearer {valid_oidc_jwt}"))
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            oidc_resp.status(),
            StatusCode::OK,
            "valid OIDC JWT on GET {route} must return 200 OK"
        );
    }

    // Without OIDC configured, `/api/v1/audit` requires `agent_bearer_token` rather than serving unauthenticated!
    let no_oidc_srv = Arc::new(ControlPlaneServer::new(
        Arc::clone(&queue),
        Arc::clone(&state_store),
        Arc::clone(&job_signer),
        ControlPlaneConfig {
            webhook_secret: Some(b"no-oidc-wh-sec".to_vec()),
            agent_bearer_token: Some(agent_token.clone()),
        },
    ));
    let no_oidc_handle = no_oidc_srv.start_http_server(bind_addr).await.unwrap();
    let no_oidc_url = format!("http://{}", no_oidc_handle.local_addr());

    let unauth_audit = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{no_oidc_url}/api/v1/audit"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_audit.status(), StatusCode::UNAUTHORIZED);

    let auth_audit = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{no_oidc_url}/api/v1/audit"))
                .header(header::AUTHORIZATION, format!("Bearer {agent_token}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(auth_audit.status(), StatusCode::OK);
    let parsed_audit: AuditListResponse =
        serde_json::from_slice(&auth_audit.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert!(parsed_audit.entries.is_empty());

    // Cross-origin `Origin` header on state-changing POST is rejected with 403 Forbidden.
    let cross_origin_claim = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base_url}/api/v1/jobs/claim"))
                .header(header::AUTHORIZATION, format!("Bearer {agent_token}"))
                .header(header::ORIGIN, "https://evil.example")
                .body(Full::new(Bytes::from_static(br#"{"worker_id":"w1"}"#)))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cross_origin_claim.status(), StatusCode::FORBIDDEN);

    no_oidc_handle.shutdown().await;
    secure_handle.shutdown().await;
}

fn count_sse_events(raw: &str) -> usize {
    raw.split("\n\n")
        .filter(|block| block.contains("event: makefast") && block.contains("data: "))
        .count()
}

fn parse_sse_events(raw: &str) -> Vec<ControlEvent> {
    let mut out = Vec::new();
    for block in raw.split("\n\n") {
        let trimmed = block.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut saw_makefast = false;
        for line in trimmed.lines() {
            if line == "event: makefast" {
                saw_makefast = true;
            } else if let Some(json_str) = line.strip_prefix("data: ") {
                assert!(saw_makefast, "expected event: makefast header before data");
                out.push(serde_json::from_str::<ControlEvent>(json_str).expect("valid event json"));
            }
        }
    }
    out
}
