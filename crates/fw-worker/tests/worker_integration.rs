//! Live async integration & security verification suite for `fw-worker`.
//!
//! Covers:
//! 1. Real `ControlPlaneServer` + 3 live `hyper` app servers (`Base-A`, `Base-B`, `Candidate`),
//!    CoW golden directory, `ReplayCorpus`, and OpenTofu `plan.json` -> Ed25519 envelope
//!    verification, CoW fork creation & cleanup, live Tri-Fork HTTP proof, DSSE receipt signing,
//!    SQLite `StateStore` persistence, and `Succeeded` transition on `ControlPlaneServer`.
//! 2. Rogue mock control plane signing `SignedJobEnvelope` with an attacker's Ed25519 key ->
//!    `ClusterAgentWorker` rejects forged envelope (`envelope_verified == false`), executes zero
//!    forks/replays, and never calls `complete_job`.
//! 3. `ManagedServiceProcess` real child process spawn with scrubbed env, loopback HTTP
//!    health-check readiness polling, and clean termination on drop.
//! 4. Raw GitHub webhook (`pull_request` / `merge_group`) jobs & `run_daemon_loop` graceful
//!    watch-channel shutdown.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use fw_control::{
    compute_github_signature, sign_job_envelope, ClusterJobSigner, ControlPlaneConfig,
    ControlPlaneServer, JobQueue,
};
use fw_forge_mcp::StateStore;
use fw_gate::{verify_receipt, ReceiptSigner};
use fw_protocol::{
    now_utc_rfc3339, AlertSource, ControlJob, ForgewayConfig, GateAction, GoldenSnapshotEntry,
    HttpMessage, IncidentAlert, IncidentReproStatus, JobKind, JobStatus, ProtocolError,
    RecordedExchange, ReplayCorpus, RiskLevel,
};
use fw_worker::{
    ClusterAgentWorker, ControlPlaneClient, ExecutableJobPayload, ManagedServiceProcess,
    ServiceLaunchSpec, WorkerConfig, WorkerError,
};
use http::{Request, Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde_json::json;
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, watch};

struct LiveHttpFixture {
    addr: SocketAddr,
    hits: Arc<AtomicUsize>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl LiveHttpFixture {
    fn origin(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn hit_count(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

impl Drop for LiveHttpFixture {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

async fn spawn_app_fixture<F>(handler: F) -> LiveHttpFixture
where
    F: Fn(&Request<Incoming>, usize) -> (StatusCode, String) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral loopback port");
    let addr = listener.local_addr().expect("local addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_for_task = Arc::clone(&hits);
    let handler = Arc::new(handler);
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else {
                        continue;
                    };
                    let _ = stream.set_nodelay(true);
                    let io = TokioIo::new(stream);
                    let handler = Arc::clone(&handler);
                    let hits_conn = Arc::clone(&hits_for_task);

                    tokio::spawn(async move {
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let handler = Arc::clone(&handler);
                            let idx = hits_conn.fetch_add(1, Ordering::SeqCst) + 1;
                            async move {
                                let (status, body) = handler(&req, idx);
                                let resp = Response::builder()
                                    .status(status)
                                    .header("content-type", "application/json")
                                    .header("x-fw-sql-queries", "3")
                                    .body(Full::new(Bytes::from(body)))
                                    .expect("response build");
                                Ok::<_, Infallible>(resp)
                            }
                        });
                        let _ = http1::Builder::new().serve_connection(io, svc).await;
                    });
                }
            }
        }
    });

    LiveHttpFixture {
        addr,
        hits,
        shutdown_tx: Some(shutdown_tx),
    }
}

fn sample_forgeway_config(approval_mode: &str) -> ForgewayConfig {
    let toml_raw = format!(
        r#"
[project]
name = "vpc-checkout-service"
default_branch = "main"
cloud = "aws"

[approval]
mode = "{approval_mode}"
require_distinct_approver = true

[fork]
mask_pii = true
"#
    );
    ForgewayConfig::from_toml_str(&toml_raw).expect("valid forgeway.toml")
}

fn sample_replay_corpus() -> ReplayCorpus {
    ReplayCorpus {
        corpus_id: "corpus-pr-101".to_string(),
        created_at_utc: "2026-11-27T12:00:00Z".to_string(),
        pii_scrubbed: true,
        exchanges: vec![
            RecordedExchange {
                exchange_id: "ex-checkout-quote".to_string(),
                recorded_at_utc: "2026-11-27T12:00:01Z".to_string(),
                inbound_request: HttpMessage {
                    method: Some("GET".to_string()),
                    path: Some("/api/quote".to_string()),
                    status: None,
                    headers: BTreeMap::new(),
                    body_utf8: String::new(),
                },
                recorded_response: HttpMessage::default(),
                outbound_calls: Vec::new(),
                sql_query_count: Some(3),
            },
            RecordedExchange {
                exchange_id: "ex-checkout-health".to_string(),
                recorded_at_utc: "2026-11-27T12:00:02Z".to_string(),
                inbound_request: HttpMessage {
                    method: Some("GET".to_string()),
                    path: Some("/api/status".to_string()),
                    status: None,
                    headers: BTreeMap::new(),
                    body_utf8: String::new(),
                },
                recorded_response: HttpMessage::default(),
                outbound_calls: Vec::new(),
                sql_query_count: Some(3),
            },
        ],
    }
}

#[tokio::test]
async fn end_to_end_verified_pr_proof_with_cow_forks_trifork_replay_opentofu_and_dsse() {
    let tmp = TempDir::new().expect("tempdir");

    // Create a Golden Parent directory containing PII/secrets to verify CoW cloning + PII masking.
    let golden_dir = tmp.path().join("golden-parent");
    fs::create_dir_all(&golden_dir).expect("create golden dir");
    fs::write(
        golden_dir.join("seed.json"),
        r#"{"customer_email":"alice@acme-corp.io","service":"checkout"}"#,
    )
    .expect("write golden seed");

    let work_root = tmp.path().join("worker-root");
    let forks_dir_for_probe = work_root.join("forks");

    // Track how many isolated CoW forks existed on disk *while* live Tri-Fork HTTP replay ran.
    let observed_forks_during_replay = Arc::new(AtomicUsize::new(0));
    let observed_masked_forks = Arc::new(AtomicUsize::new(0));

    let forks_probe_cand = forks_dir_for_probe.clone();
    let obs_count_cand = Arc::clone(&observed_forks_during_replay);
    let obs_masked_cand = Arc::clone(&observed_masked_forks);

    // 3 live Hyper HTTP/1.1 servers (`Base-A`, `Base-B`, `Candidate`) with dynamic request_id noise
    // calibrated automatically by Tri-Fork (`Base-A` vs `Base-B`).
    let base_a = spawn_app_fixture(|req, hit| {
        let body = json!({
            "path": req.uri().path(),
            "total_cents": 4200,
            "currency": "USD",
            "request_nonce": format!("base-a-{hit}"),
        })
        .to_string();
        (StatusCode::OK, body)
    })
    .await;

    let base_b = spawn_app_fixture(|req, hit| {
        let body = json!({
            "path": req.uri().path(),
            "total_cents": 4200,
            "currency": "USD",
            "request_nonce": format!("base-b-{hit}"),
        })
        .to_string();
        (StatusCode::OK, body)
    })
    .await;

    let candidate = spawn_app_fixture(move |req, hit| {
        if let Ok(entries) = fs::read_dir(&forks_probe_cand) {
            let mut dir_count = 0usize;
            let mut masked_count = 0usize;
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() && p.join(".forgeway").join("isolation.json").is_file() {
                    dir_count += 1;
                    if let Ok(seed_content) = fs::read_to_string(p.join("seed.json")) {
                        if !seed_content.contains("alice@acme-corp.io")
                            && seed_content.contains("@masked.invalid")
                        {
                            masked_count += 1;
                        }
                    }
                }
            }
            obs_count_cand.store(dir_count, Ordering::SeqCst);
            obs_masked_cand.store(masked_count, Ordering::SeqCst);
        }

        let body = json!({
            "path": req.uri().path(),
            "total_cents": 4200,
            "currency": "USD",
            "request_nonce": format!("cand-{hit}"),
        })
        .to_string();
        (StatusCode::OK, body)
    })
    .await;

    // Spin up a real `fw_control::ControlPlaneServer` with Ed25519 `ClusterJobSigner` + Bearer auth.
    let queue = Arc::new(JobQueue::open_in_memory().expect("job queue"));
    let control_state = Arc::new(StateStore::open_in_memory().expect("control state"));
    let control_signer = Arc::new(ClusterJobSigner::from_seed_bytes([0x11; 32]));
    let agent_token = "fw-vpc-secret-agent-token-9988";

    let control_server = Arc::new(ControlPlaneServer::new(
        Arc::clone(&queue),
        Arc::clone(&control_state),
        Arc::clone(&control_signer),
        ControlPlaneConfig {
            webhook_secret: Some(b"gh-webhook-secret".to_vec()),
            agent_bearer_token: Some(agent_token.to_string()),
        },
    ));
    let control_handle = Arc::clone(&control_server)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start control plane");
    let control_origin = format!("http://{}", control_handle.local_addr());

    // OpenTofu plan.json creating a tiny low-risk S3 bucket ($0 delta -> Low risk -> AutoMergeAllowed).
    let opentofu_plan_json = json!({
        "format_version": "1.2",
        "terraform_version": "1.8.2 (OpenTofu)",
        "resource_changes": [
            {
                "address": "aws_s3_bucket.artifacts",
                "type": "aws_s3_bucket",
                "name": "artifacts",
                "change": {
                    "actions": ["create"],
                    "before": null,
                    "after": { "bucket": "vpc-checkout-artifacts" }
                }
            }
        ]
    })
    .to_string();

    let exec_payload = ExecutableJobPayload {
        golden_source_dir: Some(golden_dir.to_string_lossy().into_owned()),
        corpus: Some(sample_replay_corpus()),
        base_a_origin: Some(base_a.origin()),
        base_b_origin: Some(base_b.origin()),
        candidate_origin: Some(candidate.origin()),
        iac_plan_json: Some(opentofu_plan_json),
        triggering_actor: Some("dev-alice".to_string()),
        approving_actor: Some("reviewer-bob".to_string()),
    };

    let enqueued = queue
        .enqueue(
            JobKind::PrProof,
            "acme/vpc-checkout",
            Some(101),
            "deadbeefcafebabe1234",
            &serde_json::to_string(&exec_payload).expect("serialize payload"),
        )
        .expect("enqueue PrProof job");

    // Initialize outbound-only `ClusterAgentWorker` pinned to `control_server.public_key_hex()`.
    let worker_signer = ReceiptSigner::from_seed_bytes([0x22; 32]);
    let worker_state = Arc::new(StateStore::open_in_memory().expect("worker state"));
    let worker_cfg = WorkerConfig {
        worker_id: "vpc-runner-eu-central-1a".to_string(),
        control_plane_origin: control_origin,
        agent_bearer_token: agent_token.to_string(),
        pinned_control_plane_pubkey_hex: control_server.public_key_hex(),
        work_root: work_root.clone(),
        forgeway_config: sample_forgeway_config("auto"),
    };
    let worker =
        ClusterAgentWorker::new(worker_cfg, worker_signer.clone(), Arc::clone(&worker_state))
            .expect("construct worker")
            .with_allowed_golden_root(&golden_dir);

    // Execute the claimed job!
    let outcome = worker
        .poll_and_execute_once()
        .await
        .expect("poll_and_execute_once ok")
        .expect("claimed queued job");

    assert_eq!(outcome.job_id, enqueued.job_id);
    assert_eq!(outcome.worker_id, "vpc-runner-eu-central-1a");
    assert!(outcome.envelope_verified);
    assert!(outcome.succeeded);

    let decision = outcome.decision.expect("gate decision present");
    assert!(decision.checks_passed);
    assert_eq!(decision.computed_risk, RiskLevel::Low);
    assert_eq!(decision.action, GateAction::AutoMergeAllowed);

    // Verify all 3 live Hyper app servers received both corpus exchanges!
    assert_eq!(base_a.hit_count(), 2);
    assert_eq!(base_b.hit_count(), 2);
    assert_eq!(candidate.hit_count(), 2);

    // Verify 3 isolated PII-masked CoW forks existed on disk during live replay AND were cleaned up!
    assert_eq!(observed_forks_during_replay.load(Ordering::SeqCst), 3);
    assert_eq!(observed_masked_forks.load(Ordering::SeqCst), 3);
    let remaining_fork_dirs: Vec<_> = fs::read_dir(work_root.join("forks"))
        .expect("read forks dir")
        .collect();
    assert!(
        remaining_fork_dirs.is_empty(),
        "temporary CoW forks must be cleaned up after job execution"
    );
    assert!(worker.fork_manager().list_forks().unwrap().is_empty());
    assert!(worker_state.list_forks().unwrap().is_empty());

    // Verify golden parent was untouched by shadow PII masking!
    let golden_seed_after = fs::read_to_string(golden_dir.join("seed.json")).unwrap();
    assert!(golden_seed_after.contains("alice@acme-corp.io"));

    // Verify signed Ed25519 DSSE receipt & proof run summary were saved in `StateStore`!
    let receipt_id = outcome.receipt_id.expect("receipt_id present");
    let stored_receipt = worker_state
        .get_receipt(&receipt_id)
        .expect("query receipt")
        .expect("receipt stored");
    assert!(
        verify_receipt(&stored_receipt, &worker_signer.public_key_hex())
            .expect("verify DSSE receipt")
    );

    let runs = worker_state.list_proof_runs(10).expect("list proof runs");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].repo, "acme/vpc-checkout");
    assert_eq!(runs[0].pr_number, Some(101));
    assert_eq!(runs[0].receipt_id.as_deref(), Some(receipt_id.as_str()));

    // Verify job is marked `Succeeded` on `ControlPlaneServer` and subsequent poll gets `204` (`None`)!
    let updated_job = queue
        .get_job(&enqueued.job_id)
        .expect("get job")
        .expect("job exists");
    assert_eq!(updated_job.status, JobStatus::Succeeded);
    assert_eq!(
        updated_job.worker_id.as_deref(),
        Some("vpc-runner-eu-central-1a")
    );

    let empty_poll = worker
        .poll_and_execute_once()
        .await
        .expect("second poll ok");
    assert!(empty_poll.is_none());

    control_handle.shutdown().await;
}

#[tokio::test]
async fn rejects_forged_envelope_from_rogue_control_plane_with_zero_execution() {
    let tmp = TempDir::new().expect("tempdir");
    let golden_dir = tmp.path().join("golden");
    fs::create_dir_all(&golden_dir).expect("create golden");
    fs::write(golden_dir.join("data.txt"), "sensitive").expect("write golden");

    // Spin up live target servers to prove ZERO HTTP requests hit them when envelope is forged.
    let target_spy = spawn_app_fixture(|_req, _hit| (StatusCode::OK, "{}".to_string())).await;

    let pinned_legit_signer = ClusterJobSigner::from_seed_bytes([0xAA; 32]);
    let rogue_attacker_signer = ClusterJobSigner::from_seed_bytes([0xBB; 32]);
    assert_ne!(
        pinned_legit_signer.public_key_hex(),
        rogue_attacker_signer.public_key_hex()
    );

    let complete_calls = Arc::new(AtomicUsize::new(0));
    let complete_calls_srv = Arc::clone(&complete_calls);
    let claim_calls = Arc::new(AtomicUsize::new(0));
    let claim_calls_srv = Arc::clone(&claim_calls);

    let malicious_payload = ExecutableJobPayload {
        golden_source_dir: Some(golden_dir.to_string_lossy().into_owned()),
        corpus: Some(sample_replay_corpus()),
        base_a_origin: Some(target_spy.origin()),
        base_b_origin: Some(target_spy.origin()),
        candidate_origin: Some(target_spy.origin()),
        iac_plan_json: Some(r#"{"resource_changes":[]}"#.to_string()),
        triggering_actor: Some("attacker".to_string()),
        approving_actor: Some("accomplice".to_string()),
    };

    let forged_job = ControlJob {
        job_id: "job-forged-9999".to_string(),
        kind: JobKind::PrProof,
        status: JobStatus::Running,
        repo: "acme/critical-prod".to_string(),
        pr_number: Some(666),
        commit_sha: "badc0de".to_string(),
        payload_json: serde_json::to_string(&malicious_payload).unwrap(),
        worker_id: Some("vpc-worker-sec".to_string()),
        created_at_utc: now_utc_rfc3339(),
        updated_at_utc: now_utc_rfc3339(),
        attempts: 1,
        last_error: None,
    };
    let forged_envelope =
        sign_job_envelope(&rogue_attacker_signer, forged_job).expect("rogue signs envelope");

    // Spin up rogue mock control-plane HTTP server returning the attacker-signed envelope.
    let rogue_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rogue_addr = rogue_listener.local_addr().unwrap();
    let (rogue_stop_tx, mut rogue_stop_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut rogue_stop_rx => break,
                accepted = rogue_listener.accept() => {
                    let Ok((stream, _)) = accepted else {
                        continue;
                    };
                    let io = TokioIo::new(stream);
                    let env_clone = forged_envelope.clone();
                    let complete_counter = Arc::clone(&complete_calls_srv);
                    let claim_counter = Arc::clone(&claim_calls_srv);

                    tokio::spawn(async move {
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let env_inner = env_clone.clone();
                            let complete_counter = Arc::clone(&complete_counter);
                            let claim_counter = Arc::clone(&claim_counter);
                            async move {
                                match req.uri().path() {
                                    "/api/v1/jobs/claim" => {
                                        claim_counter.fetch_add(1, Ordering::SeqCst);
                                        let body = serde_json::to_vec(&env_inner).unwrap();
                                        Ok::<_, Infallible>(
                                            Response::builder()
                                                .status(StatusCode::OK)
                                                .header("content-type", "application/json")
                                                .body(Full::new(Bytes::from(body)))
                                                .unwrap(),
                                        )
                                    }
                                    "/api/v1/jobs/complete" => {
                                        complete_counter.fetch_add(1, Ordering::SeqCst);
                                        Ok::<_, Infallible>(
                                            Response::builder()
                                                .status(StatusCode::OK)
                                                .header("content-type", "application/json")
                                                .body(Full::new(Bytes::from_static(
                                                    br#"{"job_id":"job-forged-9999","worker_id":"vpc-worker-sec","completed":true}"#,
                                                )))
                                                .unwrap(),
                                        )
                                    }
                                    _ => Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::NOT_FOUND)
                                            .body(Full::new(Bytes::new()))
                                            .unwrap(),
                                    ),
                                }
                            }
                        });
                        let _ = http1::Builder::new().serve_connection(io, svc).await;
                    });
                }
            }
        }
    });

    let work_root = tmp.path().join("sec-worker-root");
    let state_store = Arc::new(StateStore::open_in_memory().unwrap());
    let worker = ClusterAgentWorker::new(
        WorkerConfig {
            worker_id: "vpc-worker-sec".to_string(),
            control_plane_origin: format!("http://{rogue_addr}"),
            agent_bearer_token: "token-xyz".to_string(),
            pinned_control_plane_pubkey_hex: pinned_legit_signer.public_key_hex(),
            work_root: work_root.clone(),
            forgeway_config: sample_forgeway_config("auto"),
        },
        ReceiptSigner::from_seed_bytes([0xCC; 32]),
        Arc::clone(&state_store),
    )
    .expect("construct worker");

    let outcome = worker
        .poll_and_execute_once()
        .await
        .expect("poll succeeded in rejecting forged envelope")
        .expect("returned rejection outcome");

    assert_eq!(claim_calls.load(Ordering::SeqCst), 1);
    assert_eq!(outcome.job_id, "job-forged-9999");
    assert!(!outcome.envelope_verified);
    assert!(!outcome.succeeded);
    assert!(outcome.decision.is_none());
    assert!(outcome.receipt_id.is_none());

    // Zero replays executed, zero receipts stored, zero forks created, zero complete_job calls!
    assert_eq!(target_spy.hit_count(), 0);
    assert_eq!(complete_calls.load(Ordering::SeqCst), 0);
    assert!(state_store.list_receipts(10).unwrap().is_empty());
    assert!(state_store.list_proof_runs(10).unwrap().is_empty());
    assert!(worker.fork_manager().list_forks().unwrap().is_empty());

    let _ = rogue_stop_tx.send(());
}

/// Ignored helper entrypoint invoked as a real child OS process by
/// `managed_service_process_spawns_scrubs_env_probes_health_and_kills_on_drop`.
#[tokio::test]
#[ignore = "child process fixture invoked by ManagedServiceProcess test"]
async fn child_http_fixture_server() {
    let port: u16 = std::env::var("FW_CHILD_LISTEN_PORT")
        .expect("FW_CHILD_LISTEN_PORT set")
        .parse()
        .expect("valid port");

    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .expect("child bind loopback");

    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let io = TokioIo::new(stream);
        tokio::spawn(async move {
            let svc = service_fn(|req: Request<Incoming>| async move {
                // Report whether host env variables were scrubbed and explicit env was injected.
                let cargo_pkg_leaked = std::env::var_os("CARGO_PKG_NAME").is_some();
                let ld_preload_leaked = std::env::var_os("LD_PRELOAD").is_some();
                let injected_val = std::env::var("FW_EXPLICIT_CFG").unwrap_or_default();
                let port_env = std::env::var("PORT").unwrap_or_default();

                match req.uri().path() {
                    "/readyz" => {
                        let payload = json!({
                            "ready": true,
                            "cargo_pkg_leaked": cargo_pkg_leaked,
                            "ld_preload_leaked": ld_preload_leaked,
                            "explicit_cfg": injected_val,
                            "port_env": port_env,
                        });
                        Ok::<_, Infallible>(
                            Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(payload.to_string())))
                                .unwrap(),
                        )
                    }
                    _ => Ok::<_, Infallible>(
                        Response::builder()
                            .status(StatusCode::NOT_FOUND)
                            .body(Full::new(Bytes::new()))
                            .unwrap(),
                    ),
                }
            });
            let _ = http1::Builder::new().serve_connection(io, svc).await;
        });
    }
}

#[tokio::test]
async fn managed_service_process_spawns_scrubs_env_probes_health_and_kills_on_drop() {
    let tmp = TempDir::new().expect("tempdir");

    // Reserve an available loopback port, then release it immediately for the child process.
    let probe_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let free_port = probe_listener.local_addr().unwrap().port();
    drop(probe_listener);

    let current_test_bin: PathBuf = std::env::current_exe().expect("current test binary path");

    // Note: during `cargo test`, `CARGO_PKG_NAME` is always set in the parent process environment!
    assert!(std::env::var_os("CARGO_PKG_NAME").is_some());

    let spec = ServiceLaunchSpec::command(
        "ephemeral-fork-api",
        current_test_bin.to_string_lossy().into_owned(),
        [
            "child_http_fixture_server",
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ],
        tmp.path(),
        free_port,
        "/readyz",
    )
    .with_env("FW_CHILD_LISTEN_PORT", free_port.to_string())
    .with_env("FW_EXPLICIT_CFG", "sealed-fork-1")
    .with_env("LD_PRELOAD", "/tmp/evil.so")
    .with_readiness_timeout(Duration::from_secs(5))
    .with_poll_interval(Duration::from_millis(25));

    let guard = ManagedServiceProcess::spawn_and_wait_ready(spec)
        .await
        .expect("child process spawned and passed /readyz health check");

    assert!(guard.pid().is_some());
    assert_eq!(guard.port(), free_port);
    assert_eq!(guard.origin(), format!("http://127.0.0.1:{free_port}"));

    // Query `/readyz` directly to verify parent environment was scrubbed and LD_PRELOAD stripped!
    let stream = TcpStream::connect(("127.0.0.1", free_port))
        .await
        .expect("connect to live child");
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let req = Request::builder()
        .method("GET")
        .uri("/readyz")
        .header("host", format!("127.0.0.1:{free_port}"))
        .header("connection", "close")
        .body(Full::new(Bytes::new()))
        .unwrap();
    let resp = sender.send_request(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body_bytes = http_body_util::BodyExt::collect(resp.into_body())
        .await
        .unwrap()
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
    assert_eq!(body_json["ready"], true);
    assert_eq!(
        body_json["cargo_pkg_leaked"], false,
        "parent CARGO_PKG_NAME must be scrubbed from child env"
    );
    assert_eq!(
        body_json["ld_preload_leaked"], false,
        "LD_PRELOAD override must be blocked"
    );
    assert_eq!(body_json["explicit_cfg"], "sealed-fork-1");
    assert_eq!(body_json["port_env"], free_port.to_string());

    // Drop the RAII guard and prove the child process terminates and closes its listening socket!
    drop(guard);

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut closed = false;
    while Instant::now() < deadline {
        if TcpStream::connect(("127.0.0.1", free_port)).await.is_err() {
            closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        closed,
        "ManagedServiceProcess must terminate child process and release port on drop"
    );
}

#[tokio::test]
async fn daemon_loop_processes_raw_github_webhooks_and_shuts_down_cleanly() {
    let tmp = TempDir::new().expect("tempdir");

    let queue = Arc::new(JobQueue::open_in_memory().unwrap());
    let state = Arc::new(StateStore::open_in_memory().unwrap());
    let control_signer = Arc::new(ClusterJobSigner::generate());
    let webhook_secret = b"webhook-hmac-secret-42";
    let bearer = "daemon-bearer-token";

    let server = Arc::new(ControlPlaneServer::new(
        Arc::clone(&queue),
        Arc::clone(&state),
        Arc::clone(&control_signer),
        ControlPlaneConfig {
            webhook_secret: Some(webhook_secret.to_vec()),
            agent_bearer_token: Some(bearer.to_string()),
        },
    ));
    let srv_handle = Arc::clone(&server)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let origin = format!("http://{}", srv_handle.local_addr());

    // Enqueue 1 pull_request webhook + 1 merge_group webhook via real HMAC-verified HTTP POSTs!
    for (event_name, payload_val) in [
        (
            "pull_request",
            json!({
                "action": "opened",
                "number": 77,
                "repository": { "full_name": "acme/payments" },
                "sender": { "login": "alice-gh" },
                "pull_request": {
                    "number": 77,
                    "head": { "sha": "1111aaaa" },
                    "base": { "sha": "0000bbbb" }
                }
            }),
        ),
        (
            "merge_group",
            json!({
                "action": "checks_requested",
                "repository": { "full_name": "acme/payments" },
                "sender": { "login": "github-merge-queue[bot]" },
                "merge_group": {
                    "head_sha": "2222cccc",
                    "base_sha": "0000bbbb"
                }
            }),
        ),
    ] {
        let raw_bytes = serde_json::to_vec(&payload_val).unwrap();
        let sig = compute_github_signature(webhook_secret, &raw_bytes);
        let stream = TcpStream::connect(srv_handle.local_addr()).await.unwrap();
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let req = Request::builder()
            .method("POST")
            .uri("/webhooks/github")
            .header("host", srv_handle.local_addr().to_string())
            .header("content-type", "application/json")
            .header("x-github-event", event_name)
            .header("x-hub-signature-256", sig)
            .header("connection", "close")
            .body(Full::new(Bytes::from(raw_bytes)))
            .unwrap();
        let resp = sender.send_request(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
    }

    // Verify unauthorized bearer token is rejected cleanly by `ControlPlaneClient`.
    let bad_client = ControlPlaneClient::new(&origin, "wrong-token").unwrap();
    let unauth_err = bad_client.claim_signed_job("worker-1").await.unwrap_err();
    let proto_err: ProtocolError = unauth_err.into();
    assert!(proto_err.to_string().contains("401"));

    // Start `ClusterAgentWorker::run_daemon_loop` and stop via `watch` channel once both jobs finish.
    let worker_state = Arc::new(StateStore::open_in_memory().unwrap());
    let worker = Arc::new(
        ClusterAgentWorker::new(
            WorkerConfig {
                worker_id: "daemon-worker-1".to_string(),
                control_plane_origin: origin,
                agent_bearer_token: bearer.to_string(),
                pinned_control_plane_pubkey_hex: server.public_key_hex(),
                work_root: tmp.path().join("daemon-work"),
                forgeway_config: sample_forgeway_config("ask"),
            },
            ReceiptSigner::generate(),
            Arc::clone(&worker_state),
        )
        .unwrap(),
    );

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let worker_task = {
        let w = Arc::clone(&worker);
        tokio::spawn(async move {
            w.run_daemon_loop(Duration::from_millis(20), shutdown_rx)
                .await
        })
    };

    let wait_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < wait_deadline {
        if worker_state.list_receipts(10).unwrap().len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    shutdown_tx.send(true).unwrap();
    let processed_count = worker_task.await.unwrap().expect("daemon loop clean exit");
    assert_eq!(processed_count, 2);

    let jobs = queue.list_jobs(10).unwrap();
    assert_eq!(jobs.len(), 2);
    assert!(jobs.iter().all(|j| j.status == JobStatus::Succeeded));

    // Also verify WorkerError -> ProtocolError conversion trait contract.
    let cfg_err = WorkerError::InvalidConfig("bad worker id".to_string());
    let converted: ProtocolError = cfg_err.into();
    assert!(matches!(converted, ProtocolError::InvalidConfig(_)));

    srv_handle.shutdown().await;
}

#[tokio::test]
async fn tampered_envelope_payload_and_process_guard_failure_modes_are_handled_safely() {
    let tmp = TempDir::new().expect("tempdir");

    // 1. Legitimate signer signs job, then rogue proxy tampers with `job.payload_json`.
    let legit_signer = ClusterJobSigner::from_seed_bytes([0x55; 32]);
    let job = ControlJob {
        job_id: "job-tampered-1".to_string(),
        kind: JobKind::PrProof,
        status: JobStatus::Running,
        repo: "acme/api".to_string(),
        pr_number: Some(9),
        commit_sha: "abc1234".to_string(),
        payload_json: r#"{"triggering_actor":"alice"}"#.to_string(),
        worker_id: Some("w-1".to_string()),
        created_at_utc: now_utc_rfc3339(),
        updated_at_utc: now_utc_rfc3339(),
        attempts: 1,
        last_error: None,
    };
    let mut tampered_env = sign_job_envelope(&legit_signer, job).unwrap();
    tampered_env.job.payload_json =
        r#"{"triggering_actor":"alice","approving_actor":"mallory"}"#.to_string();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else {
                        continue;
                    };
                    let env_clone = tampered_env.clone();
                    let io = TokioIo::new(stream);
                    tokio::spawn(async move {
                        let svc = service_fn(move |_req: Request<Incoming>| {
                            let body = serde_json::to_vec(&env_clone).unwrap();
                            async move {
                                Ok::<_, Infallible>(
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .header("content-type", "application/json")
                                        .body(Full::new(Bytes::from(body)))
                                        .unwrap(),
                                )
                            }
                        });
                        let _ = http1::Builder::new().serve_connection(io, svc).await;
                    });
                }
            }
        }
    });

    let store = Arc::new(StateStore::open_in_memory().unwrap());
    let worker = ClusterAgentWorker::new(
        WorkerConfig {
            worker_id: "w-1".to_string(),
            control_plane_origin: format!("http://{addr}"),
            agent_bearer_token: String::new(),
            pinned_control_plane_pubkey_hex: legit_signer.public_key_hex(),
            work_root: tmp.path().join("tampered-work"),
            forgeway_config: sample_forgeway_config("ask"),
        },
        ReceiptSigner::generate(),
        store,
    )
    .unwrap();

    let outcome = worker
        .poll_and_execute_once()
        .await
        .unwrap()
        .expect("tampered outcome");
    assert!(!outcome.envelope_verified);
    assert!(!outcome.succeeded);
    let _ = stop_tx.send(());

    // 2. ManagedServiceProcess probe-only timeout against an unbound port returns HealthCheckTimeout.
    let reserve = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_port = reserve.local_addr().unwrap().port();
    drop(reserve);

    let timeout_spec = ServiceLaunchSpec::probe_only("dead-svc", tmp.path(), dead_port, "/healthz")
        .with_readiness_timeout(Duration::from_millis(80))
        .with_poll_interval(Duration::from_millis(20));
    let timeout_err = ManagedServiceProcess::spawn_and_wait_ready(timeout_spec)
        .await
        .unwrap_err();
    assert!(matches!(
        timeout_err,
        WorkerError::HealthCheckTimeout { .. }
    ));
}

#[tokio::test]
async fn worker_incident_repro_loads_pre_incident_snapshot_creates_cow_fork_and_proves_fix() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let work_root = tmp.path().join("worker-incident-root");
    let snap_dir = work_root.join("golden-snap-pre-incident");
    fs::create_dir_all(&snap_dir).expect("mkdir snap_dir");
    fs::write(
        snap_dir.join("seed.json"),
        r#"{"email":"incident-user@acme.io","status":"healthy"}"#,
    )
    .expect("write seed.json");

    let forks_dir_for_probe = work_root.join("forks");
    let observed_repro_forks = Arc::new(AtomicUsize::new(0));
    let probe_forks = forks_dir_for_probe.clone();
    let probe_counter = Arc::clone(&observed_repro_forks);

    let broken_srv = spawn_app_fixture(move |_req, _hit| {
        if let Ok(entries) = fs::read_dir(&probe_forks) {
            let count = entries
                .flatten()
                .filter(|e| e.path().is_dir() && e.path().join("seed.json").is_file())
                .count();
            probe_counter.store(count, Ordering::SeqCst);
        }
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            r#"{"error":"null_currency_crash"}"#.to_string(),
        )
    })
    .await;

    let fixed_srv = spawn_app_fixture(|_req, _hit| {
        (
            StatusCode::OK,
            r#"{"ok":true,"currency":"USD"}"#.to_string(),
        )
    })
    .await;

    let queue = Arc::new(JobQueue::open_in_memory().expect("job queue"));
    let control_state = Arc::new(StateStore::open_in_memory().expect("control state"));
    let control_signer = Arc::new(ClusterJobSigner::from_seed_bytes([0x33; 32]));
    let agent_token = "fw-incident-worker-token-777";

    let control_server = Arc::new(ControlPlaneServer::new(
        Arc::clone(&queue),
        Arc::clone(&control_state),
        Arc::clone(&control_signer),
        ControlPlaneConfig {
            webhook_secret: Some(b"wh-sec".to_vec()),
            agent_bearer_token: Some(agent_token.to_string()),
        },
    ));
    let control_handle = Arc::clone(&control_server)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start control plane");

    let payload = json!({
        "alert": IncidentAlert {
            incident_id: "inc-worker-fork-1".to_string(),
            source: AlertSource::PagerDuty,
            service: "checkout".to_string(),
            title: "500 on /api/checkout".to_string(),
            triggered_at_utc: "2026-12-26T00:10:00Z".to_string(),
            failing_route: Some("/api/checkout".to_string()),
            error_rate_pct: Some(42.0),
            metadata: BTreeMap::new(),
        },
        "corpus": ReplayCorpus {
            corpus_id: "inc-corpus-1".to_string(),
            created_at_utc: "2026-12-26T00:09:00Z".to_string(),
            pii_scrubbed: true,
            exchanges: vec![RecordedExchange {
                exchange_id: "ex-inc-1".to_string(),
                recorded_at_utc: "2026-12-26T00:09:00Z".to_string(),
                inbound_request: HttpMessage {
                    method: Some("POST".to_string()),
                    path: Some("/api/checkout".to_string()),
                    status: None,
                    headers: BTreeMap::new(),
                    body_utf8: r#"{"amount":100}"#.to_string(),
                },
                recorded_response: HttpMessage {
                    method: None,
                    path: None,
                    status: Some(200),
                    headers: BTreeMap::new(),
                    body_utf8: r#"{"ok":true}"#.to_string(),
                },
                outbound_calls: Vec::new(),
                sql_query_count: None,
            }],
        },
        "broken_origin": broken_srv.origin(),
        "candidate_fix_origin": fixed_srv.origin(),
        "candidate_fix_commit": "fixsha999",
        "repo": "acme/checkout",
        "fork_target_root": work_root.join("forks"),
        "mask_salt": "salt-worker-inc",
        "safety_margin_secs": 30,
        "snapshots": [
            GoldenSnapshotEntry {
                snapshot_id: "snap-pre-inc-01".to_string(),
                created_at_utc: "2026-12-26T00:05:00Z".to_string(),
                path: snap_dir.to_string_lossy().into_owned(),
                commit_sha: "basesha123".to_string(),
            }
        ],
    });

    let enqueued = queue
        .enqueue(
            JobKind::IncidentRepro,
            "acme/checkout",
            Some(91),
            "fixsha999",
            &payload.to_string(),
        )
        .expect("enqueue IncidentRepro job");
    let job_id = enqueued.job_id;

    let worker_state = Arc::new(StateStore::open_in_memory().expect("worker state"));
    let worker_signer = ReceiptSigner::from_seed_bytes([0x44; 32]);
    let worker = ClusterAgentWorker::new(
        WorkerConfig {
            worker_id: "w-inc-1".to_string(),
            control_plane_origin: format!("http://{}", control_handle.local_addr()),
            agent_bearer_token: agent_token.to_string(),
            pinned_control_plane_pubkey_hex: control_signer.public_key_hex(),
            work_root: work_root.clone(),
            forgeway_config: sample_forgeway_config("ask"),
        },
        worker_signer,
        Arc::clone(&worker_state),
    )
    .expect("init incident worker");

    let outcome = worker
        .poll_and_execute_once()
        .await
        .expect("execute incident job")
        .expect("claimed incident job");
    assert!(outcome.envelope_verified);
    assert!(outcome.succeeded, "incident job failed: {}", outcome.detail);
    assert!(
        observed_repro_forks.load(Ordering::SeqCst) >= 1,
        "worker must create a real pre-incident CoW fork before replaying incident traffic"
    );

    let saved_incident = worker
        .incident_store()
        .get_incident("inc-worker-fork-1")
        .expect("read incident")
        .expect("persisted incident report");
    assert_eq!(saved_incident.status, IncidentReproStatus::FixProven);
    assert_eq!(
        saved_incident.selected_snapshot_id.as_deref(),
        Some("snap-pre-inc-01")
    );
    assert!(
        saved_incident.repro_fork_id.is_some(),
        "incident report must record the created repro_fork_id"
    );
    // Ephemeral repro fork must be torn down cleanly after job completion.
    let leftover_forks = fs::read_dir(&forks_dir_for_probe)
        .expect("read forks dir")
        .flatten()
        .filter(|e| e.path().is_dir())
        .count();
    assert_eq!(leftover_forks, 0, "repro fork should be cleaned up");

    let finished_job = queue.get_job(&job_id).unwrap().unwrap();
    assert_eq!(finished_job.status, JobStatus::Succeeded);

    // Also verify snapshot path confinement: an out-of-root snapshot in the payload must be rejected.
    let outside_dir = tempfile::tempdir().expect("outside dir");
    let mut bad_payload = payload.clone();
    bad_payload["snapshots"][0]["path"] = json!(outside_dir.path().to_string_lossy().into_owned());
    let _bad_enqueued = queue
        .enqueue(
            JobKind::IncidentRepro,
            "acme/checkout",
            Some(92),
            "fixsha999",
            &bad_payload.to_string(),
        )
        .expect("enqueue traversal job");
    let bad_err = worker
        .poll_and_execute_once()
        .await
        .expect_err("snapshot path outside allowed roots must be rejected");
    assert!(
        bad_err
            .to_string()
            .contains("outside worker allowlisted roots"),
        "expected path confinement rejection, got: {bad_err}"
    );

    control_handle.shutdown().await;
    drop(broken_srv);
    drop(fixed_srv);
}
