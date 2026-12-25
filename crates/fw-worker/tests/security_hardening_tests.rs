use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use fw_control::{
    sign_job_envelope, ClusterJobSigner, ControlPlaneConfig, ControlPlaneServer, JobQueue,
};
use fw_forge_mcp::StateStore;
use fw_gate::ReceiptSigner;
use fw_protocol::{
    ForgewayConfig, HttpMessage, JobKind, JobStatus, RecordedExchange, ReplayCorpus,
};
use fw_worker::{ClusterAgentWorker, ControlPlaneClient, ExecutableJobPayload, WorkerConfig};
use http::{Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde_json::json;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::watch;

#[test]
fn new_09_control_plane_client_enforces_https_for_non_loopback() {
    assert!(ControlPlaneClient::new("http://control.prod.example.com", "tok").is_err());
    assert!(ControlPlaneClient::new("http://10.0.0.10:8080", "tok").is_err());
    assert!(ControlPlaneClient::new("https://control.prod.example.com", "tok").is_ok());
    assert!(ControlPlaneClient::new("http://127.0.0.1:8080", "tok").is_ok());
    assert!(ControlPlaneClient::new("http://localhost:8080", "tok").is_ok());
}

#[tokio::test]
async fn new_07_worker_confines_golden_source_dir_and_blocks_ssrf_replay_origins() {
    let tmp = TempDir::new().unwrap();
    let outside_dir = tmp.path().join("outside-secret");
    std::fs::create_dir_all(&outside_dir).unwrap();
    std::fs::write(outside_dir.join("secret.txt"), "top-secret").unwrap();

    let work_root = tmp.path().join("worker-root");
    let queue = Arc::new(JobQueue::open_in_memory().unwrap());
    let cp_store = Arc::new(StateStore::open_in_memory().unwrap());
    let job_signer = Arc::new(ClusterJobSigner::generate());
    let bearer = "wk-sec-tok";

    let server = Arc::new(ControlPlaneServer::new(
        Arc::clone(&queue),
        cp_store,
        Arc::clone(&job_signer),
        ControlPlaneConfig {
            webhook_secret: None,
            agent_bearer_token: Some(bearer.to_string()),
        },
    ));
    let handle = Arc::clone(&server)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let cp_origin = format!("http://{}", handle.local_addr());

    let worker = ClusterAgentWorker::new(
        WorkerConfig {
            worker_id: "wk-confined".to_string(),
            control_plane_origin: cp_origin,
            agent_bearer_token: bearer.to_string(),
            pinned_control_plane_pubkey_hex: job_signer.public_key_hex(),
            work_root: work_root.clone(),
            forgeway_config: ForgewayConfig::named("confined"),
        },
        ReceiptSigner::generate(),
        Arc::new(StateStore::open_in_memory().unwrap()),
    )
    .unwrap();

    // 1. golden_source_dir pointing outside work_root (sibling / traversal) MUST be rejected
    let traversal_payload = ExecutableJobPayload {
        golden_source_dir: Some(outside_dir.to_string_lossy().into_owned()),
        ..Default::default()
    };
    queue
        .enqueue(
            JobKind::PrProof,
            "acme/app",
            Some(1),
            "sha1",
            &serde_json::to_string(&traversal_payload).unwrap(),
        )
        .unwrap();
    let err = worker
        .poll_and_execute_once()
        .await
        .expect_err("golden_source_dir outside allowed roots must be rejected");
    assert!(err.to_string().contains("outside worker allowlisted roots"));

    // 2. Non-loopback SSRF replay target (AWS IMDS 169.254.169.254) MUST be rejected
    let ssrf_corpus = ReplayCorpus {
        corpus_id: "corp-ssrf".to_string(),
        created_at_utc: "2026-12-07T00:00:00Z".to_string(),
        pii_scrubbed: true,
        exchanges: vec![RecordedExchange {
            exchange_id: "ex-1".to_string(),
            recorded_at_utc: "2026-12-07T00:00:00Z".to_string(),
            inbound_request: HttpMessage {
                method: Some("GET".to_string()),
                path: Some("/latest/meta-data/".to_string()),
                status: None,
                headers: BTreeMap::new(),
                body_utf8: String::new(),
            },
            recorded_response: HttpMessage {
                method: None,
                path: None,
                status: Some(200),
                headers: BTreeMap::new(),
                body_utf8: String::new(),
            },
            outbound_calls: Vec::new(),
            sql_query_count: None,
        }],
    };
    let ssrf_payload = ExecutableJobPayload {
        corpus: Some(ssrf_corpus),
        base_a_origin: Some("http://169.254.169.254".to_string()),
        base_b_origin: Some("http://127.0.0.1:9999".to_string()),
        candidate_origin: Some("http://127.0.0.1:9999".to_string()),
        ..Default::default()
    };
    queue
        .enqueue(
            JobKind::PrProof,
            "acme/app",
            Some(2),
            "sha2",
            &serde_json::to_string(&ssrf_payload).unwrap(),
        )
        .unwrap();
    let ssrf_err = worker
        .poll_and_execute_once()
        .await
        .expect_err("SSRF replay origin must be rejected");
    assert!(ssrf_err.to_string().contains("not loopback"));

    handle.shutdown().await;
}

#[tokio::test]
async fn new_08_worker_rejects_mismatched_worker_id_and_replayed_envelopes() {
    let job_signer = Arc::new(ClusterJobSigner::generate());
    let req_count = Arc::new(AtomicUsize::new(0));
    let req_count_srv = Arc::clone(&req_count);
    let signer_srv = Arc::clone(&job_signer);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    // Custom server serving:
    // #1: valid signed envelope addressed to a DIFFERENT worker_id ("other-worker")
    // #2: valid signed envelope addressed to "target-worker" (attempts=1)
    // #3: exact replay of #2 (same job_id & attempts=1)
    let srv_task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let count = Arc::clone(&req_count_srv);
            let signer = Arc::clone(&signer_srv);
            tokio::spawn(async move {
                let svc = service_fn(move |req: http::Request<Incoming>| {
                    let count = Arc::clone(&count);
                    let signer = Arc::clone(&signer);
                    async move {
                        if req.uri().path().ends_with("/complete") {
                            return Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .body(Full::new(Bytes::from(
                                        json!({"job_id":"job-replay","worker_id":"target-worker","completed":true}).to_string(),
                                    )))
                                    .unwrap(),
                            );
                        }
                        let n = count.fetch_add(1, Ordering::SeqCst) + 1;
                        let (job_id, target_worker) = match n {
                            1 => ("job-wrong-worker", "other-worker"),
                            _ => ("job-replay", "target-worker"),
                        };
                        let job = fw_protocol::ControlJob {
                            job_id: job_id.to_string(),
                            kind: JobKind::PrProof,
                            status: JobStatus::Running,
                            repo: "acme/app".to_string(),
                            pr_number: Some(5),
                            commit_sha: "sha5".to_string(),
                            payload_json: "{}".to_string(),
                            worker_id: Some(target_worker.to_string()),
                            created_at_utc: fw_protocol::now_utc_rfc3339(),
                            updated_at_utc: fw_protocol::now_utc_rfc3339(),
                            attempts: 1,
                            last_error: None,
                        };
                        let env = sign_job_envelope(signer.as_ref(), job).unwrap();
                        Ok::<_, Infallible>(
                            Response::builder()
                                .status(StatusCode::OK)
                                .body(Full::new(Bytes::from(serde_json::to_vec(&env).unwrap())))
                                .unwrap(),
                        )
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });

    let tmp = TempDir::new().unwrap();
    let worker = ClusterAgentWorker::new(
        WorkerConfig {
            worker_id: "target-worker".to_string(),
            control_plane_origin: format!("http://{addr}"),
            agent_bearer_token: "tok".to_string(),
            pinned_control_plane_pubkey_hex: job_signer.public_key_hex(),
            work_root: tmp.path().to_path_buf(),
            forgeway_config: ForgewayConfig::named("app"),
        },
        ReceiptSigner::generate(),
        Arc::new(StateStore::open_in_memory().unwrap()),
    )
    .unwrap();

    // #1: mismatched worker_id -> rejected
    let out1 = worker.poll_and_execute_once().await.unwrap().unwrap();
    assert!(!out1.envelope_verified);
    assert!(out1.detail.contains("worker_id"));

    // #2: valid addressed envelope -> accepted & executed
    let out2 = worker.poll_and_execute_once().await.unwrap().unwrap();
    assert!(out2.envelope_verified);
    assert!(out2.succeeded);

    // #3: replay of same (job_id, attempts=1) -> rejected
    let out3 = worker.poll_and_execute_once().await.unwrap().unwrap();
    assert!(!out3.envelope_verified);
    assert!(out3.detail.contains("replayed"));

    srv_task.abort();
}

#[tokio::test]
async fn h2_daemon_loop_survives_transient_errors_and_processes_subsequent_jobs() {
    let job_signer = Arc::new(ClusterJobSigner::generate());
    let claim_calls = Arc::new(AtomicUsize::new(0));
    let claim_calls_srv = Arc::clone(&claim_calls);
    let signer_srv = Arc::clone(&job_signer);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    // First 2 claim polls fail with HTTP 500; 3rd returns a valid job; 4th+ returns 204.
    let srv_task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let calls = Arc::clone(&claim_calls_srv);
            let signer = Arc::clone(&signer_srv);
            tokio::spawn(async move {
                let svc = service_fn(move |req: http::Request<Incoming>| {
                    let calls = Arc::clone(&calls);
                    let signer = Arc::clone(&signer);
                    async move {
                        if req.uri().path().ends_with("/complete") {
                            return Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .body(Full::new(Bytes::from(
                                        json!({"job_id":"job-recovered","worker_id":"wk-resilient","completed":true}).to_string(),
                                    )))
                                    .unwrap(),
                            );
                        }
                        let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                        if n <= 2 {
                            return Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                                    .body(Full::new(Bytes::from("transient outage")))
                                    .unwrap(),
                            );
                        }
                        if n == 3 {
                            let job = fw_protocol::ControlJob {
                                job_id: "job-recovered".to_string(),
                                kind: JobKind::PrProof,
                                status: JobStatus::Running,
                                repo: "acme/app".to_string(),
                                pr_number: Some(1),
                                commit_sha: "sha1".to_string(),
                                payload_json: "{}".to_string(),
                                worker_id: Some("wk-resilient".to_string()),
                                created_at_utc: fw_protocol::now_utc_rfc3339(),
                                updated_at_utc: fw_protocol::now_utc_rfc3339(),
                                attempts: 1,
                                last_error: None,
                            };
                            let env = sign_job_envelope(signer.as_ref(), job).unwrap();
                            return Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .body(Full::new(Bytes::from(serde_json::to_vec(&env).unwrap())))
                                    .unwrap(),
                            );
                        }
                        Ok::<_, Infallible>(
                            Response::builder()
                                .status(StatusCode::NO_CONTENT)
                                .body(Full::new(Bytes::new()))
                                .unwrap(),
                        )
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });

    let tmp = TempDir::new().unwrap();
    let worker = Arc::new(
        ClusterAgentWorker::new(
            WorkerConfig {
                worker_id: "wk-resilient".to_string(),
                control_plane_origin: format!("http://{addr}"),
                agent_bearer_token: "tok".to_string(),
                pinned_control_plane_pubkey_hex: job_signer.public_key_hex(),
                work_root: tmp.path().to_path_buf(),
                forgeway_config: ForgewayConfig::named("app"),
            },
            ReceiptSigner::generate(),
            Arc::new(StateStore::open_in_memory().unwrap()),
        )
        .unwrap(),
    );

    let (tx, rx) = watch::channel(false);
    let worker_bg = Arc::clone(&worker);
    let loop_handle = tokio::spawn(async move {
        worker_bg
            .run_daemon_loop(Duration::from_millis(10), rx)
            .await
    });

    // Wait until at least 4 polls occur (2 errors + 1 job + 1 idle)
    for _ in 0..50 {
        if claim_calls.load(Ordering::SeqCst) >= 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let _ = tx.send(true);
    let processed = loop_handle
        .await
        .unwrap()
        .expect("daemon loop must not exit on transient errors");
    assert_eq!(
        processed, 1,
        "daemon must survive transient 500s and process the recovered job"
    );

    srv_task.abort();
}
