//! Slice 7 integration tests: Unified Control Plane + Embedded Air-Gapped Console SPA +
//! Worker `result_summary` reporting and state/SSE exposure.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use fw_control::{
    ClaimJobRequest, ClusterJobSigner, CompleteJobRequest, CompleteJobResponse, ControlPlaneConfig,
    ControlPlaneServer, ControlStateResponse, JobQueue, SignedJobEnvelope,
};
use fw_forge_mcp::StateStore;
use fw_gate::{verify_receipt, ReceiptSigner};
use fw_protocol::{ControlEvent, DashboardSnapshot, ForgewayConfig, JobKind, JobStatus};
use fw_ui::ConsoleExtendedSnapshot;
use fw_worker::{ClusterAgentWorker, WorkerConfig};
use http::{header, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::json;
use tempfile::TempDir;

fn parse_sse_events(raw: &str) -> Vec<ControlEvent> {
    let mut out = Vec::new();
    for block in raw.split("\n\n") {
        let trimmed = block.trim();
        if trimmed.is_empty() {
            continue;
        }
        for line in trimmed.lines() {
            if let Some(data) = line.strip_prefix("data:") {
                if let Ok(ev) = serde_json::from_str::<ControlEvent>(data.trim()) {
                    out.push(ev);
                }
            }
        }
    }
    out
}

fn extract_asset_paths_from_html(html: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for needle in ["src=\"/assets/", "href=\"/assets/"] {
        let mut rest = html;
        while let Some(idx) = rest.find(needle) {
            let after_prefix = &rest[idx + needle.len()..];
            if let Some(end_quote) = after_prefix.find('"') {
                paths.push(format!("/assets/{}", &after_prefix[..end_quote]));
                rest = &after_prefix[end_quote + 1..];
            } else {
                break;
            }
        }
    }
    paths
}

#[tokio::test]
async fn control_plane_serves_unified_spa_snapshot_openapi_sse_and_result_summary() {
    let queue = Arc::new(JobQueue::open_in_memory().expect("open queue"));
    let state_store = Arc::new(StateStore::open_in_memory().expect("open state store"));
    let job_signer = Arc::new(ClusterJobSigner::generate());
    let bearer = "slice7-agent-token";

    let server = Arc::new(ControlPlaneServer::new(
        Arc::clone(&queue),
        Arc::clone(&state_store),
        Arc::clone(&job_signer),
        ControlPlaneConfig {
            webhook_secret: None,
            agent_bearer_token: Some(bearer.to_string()),
        },
    ));
    let handle = Arc::clone(&server)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start control plane");
    let base_url = format!("http://{}", handle.local_addr());
    let client = Client::builder(TokioExecutor::new()).build_http::<Full<Bytes>>();

    // 1. Embedded air-gapped React/Vite SPA at `/`
    let root_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base_url}/"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(root_resp.status(), StatusCode::OK);
    let root_ct = root_resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert!(
        root_ct.contains("text/html"),
        "unexpected root ct: {root_ct}"
    );
    assert!(root_resp
        .headers()
        .contains_key(header::CONTENT_SECURITY_POLICY));
    let root_html = String::from_utf8(
        root_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(root_html.contains("Forgeway"));

    // Serve every referenced `/assets/*` bundle file directly from the same port
    let asset_paths = extract_asset_paths_from_html(&root_html);
    assert!(
        !asset_paths.is_empty(),
        "embedded React/Vite index.html should reference /assets/* files"
    );
    for asset_path in &asset_paths {
        let asset_resp = client
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!("{base_url}{asset_path}"))
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            asset_resp.status(),
            StatusCode::OK,
            "failed to serve embedded asset {asset_path}"
        );
        let cache_ctrl = asset_resp
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(cache_ctrl.contains("immutable"));
        let bytes = asset_resp.into_body().collect().await.unwrap().to_bytes();
        assert!(!bytes.is_empty());
    }

    // PWA manifest, service worker, icon, and traversal protection
    for (path, expected_ct_substr) in [
        ("/manifest.webmanifest", "manifest+json"),
        ("/sw.js", "javascript"),
        ("/icon.svg", "image/svg+xml"),
    ] {
        let resp = client
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!("{base_url}{path}"))
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "expected 200 for {path}");
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            ct.contains(expected_ct_substr),
            "unexpected content-type `{ct}` for {path}"
        );
    }

    let traversal_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base_url}/../Cargo.toml"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(traversal_resp.status(), StatusCode::NOT_FOUND);

    // 2. OpenAPI 3.1.0 spec on the same port
    let openapi_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base_url}/openapi.json"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(openapi_resp.status(), StatusCode::OK);
    let openapi_json: serde_json::Value =
        serde_json::from_slice(&openapi_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(openapi_json["openapi"], "3.1.0");

    // 3. Subscribe to live `/api/v1/events` SSE stream
    let sse_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base_url}/api/v1/events"))
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    assert_eq!(
        sse_resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/event-stream")
    );
    let mut sse_body = sse_resp.into_body();

    // 4. Enqueue two jobs, claim both, complete #1 WITH `result_summary` and #2 WITHOUT it
    let job1 = queue
        .enqueue(
            JobKind::PrProof,
            "acme/payments",
            Some(101),
            "sha-101",
            "{}",
        )
        .unwrap();
    let job2 = queue
        .enqueue(
            JobKind::PrProof,
            "acme/payments",
            Some(102),
            "sha-102",
            "{}",
        )
        .unwrap();

    for worker in ["worker-rich", "worker-legacy"] {
        let claim_resp = client
            .request(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("{base_url}/api/v1/jobs/claim"))
                    .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                    .body(Full::new(Bytes::from(
                        serde_json::to_vec(&ClaimJobRequest {
                            worker_id: worker.to_string(),
                        })
                        .unwrap(),
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(claim_resp.status(), StatusCode::OK);
        let _env: SignedJobEnvelope =
            serde_json::from_slice(&claim_resp.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
    }

    let rich_summary = json!({
        "verdict": "approved",
        "receipt_id": "rcpt-custom-101",
        "checks_passed": true,
        "divergent_requests": 0
    });
    let complete1_resp = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base_url}/api/v1/jobs/complete"))
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Full::new(Bytes::from(
                    serde_json::to_vec(&CompleteJobRequest {
                        job_id: job1.job_id.clone(),
                        worker_id: "worker-rich".to_string(),
                        result_summary: Some(rich_summary.clone()),
                    })
                    .unwrap(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(complete1_resp.status(), StatusCode::OK);
    let complete1_body: CompleteJobResponse = serde_json::from_slice(
        &complete1_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert!(complete1_body.completed);

    // Backwards-compatible request JSON omitting `result_summary` completely
    let legacy_complete_body = json!({
        "job_id": job2.job_id,
        "worker_id": "worker-legacy"
    });
    let complete2_resp = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base_url}/api/v1/jobs/complete"))
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Full::new(Bytes::from(
                    serde_json::to_vec(&legacy_complete_body).unwrap(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(complete2_resp.status(), StatusCode::OK);
    let complete2_parsed: CompleteJobResponse = serde_json::from_slice(
        &complete2_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert!(complete2_parsed.completed);

    // 5. Verify `/api/v1/state` reflects completed worker job results
    let state_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base_url}/api/v1/state"))
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(state_resp.status(), StatusCode::OK);
    let state_snap: ControlStateResponse =
        serde_json::from_slice(&state_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(state_snap.completed_job_results.len(), 1);
    assert_eq!(state_snap.completed_job_results[0].job_id, job1.job_id);
    assert_eq!(state_snap.completed_job_results[0].worker_id, "worker-rich");
    assert_eq!(
        state_snap.completed_job_results[0].result_summary,
        rich_summary
    );

    // 6. Verify `/api/snapshot` & `/api/extended-snapshot` on the same port
    let snap_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base_url}/api/snapshot"))
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(snap_resp.status(), StatusCode::OK);
    let snapshot: DashboardSnapshot =
        serde_json::from_slice(&snap_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(snapshot.public_key_hex, job_signer.public_key_hex());
    assert_eq!(snapshot.queued_jobs.len(), 2);
    assert!(snapshot
        .queued_jobs
        .iter()
        .all(|j| j.status == JobStatus::Succeeded));

    let ext_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base_url}/api/extended-snapshot"))
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ext_resp.status(), StatusCode::OK);
    let ext_snap: ConsoleExtendedSnapshot =
        serde_json::from_slice(&ext_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(ext_snap.snapshot.queued_jobs.len(), 2);

    // 7. Verify live SSE stream delivered the `job.completed` event containing `result_summary`
    let mut sse_buf = String::new();
    while parse_sse_events(&sse_buf).len() < 4 {
        let frame = tokio::time::timeout(Duration::from_secs(3), sse_body.frame())
            .await
            .expect("SSE timeout")
            .expect("SSE stream ended")
            .expect("SSE frame error");
        if let Ok(data) = frame.into_data() {
            sse_buf.push_str(std::str::from_utf8(&data).unwrap());
        }
    }
    let events = parse_sse_events(&sse_buf);
    let completed_with_summary = events
        .iter()
        .find(|e| e.event_type == "job.completed" && e.payload["job_id"] == job1.job_id)
        .expect("job1 job.completed SSE event");
    assert_eq!(
        completed_with_summary.payload["result_summary"],
        rich_summary
    );

    let completed_legacy = events
        .iter()
        .find(|e| e.event_type == "job.completed" && e.payload["job_id"] == job2.job_id)
        .expect("job2 job.completed SSE event");
    assert!(completed_legacy.payload.get("result_summary").is_none());

    handle.shutdown().await;
}

#[tokio::test]
async fn cluster_agent_worker_ships_result_summary_to_control_plane_state_and_sse() {
    let queue = Arc::new(JobQueue::open_in_memory().expect("open queue"));
    let control_state_store = Arc::new(StateStore::open_in_memory().expect("open control store"));
    let worker_state_store = Arc::new(StateStore::open_in_memory().expect("open worker store"));
    let job_signer = Arc::new(ClusterJobSigner::generate());
    let worker_receipt_signer = ReceiptSigner::generate();
    let bearer = "worker-slice7-bearer";

    let server = Arc::new(ControlPlaneServer::new(
        Arc::clone(&queue),
        Arc::clone(&control_state_store),
        Arc::clone(&job_signer),
        ControlPlaneConfig {
            webhook_secret: None,
            agent_bearer_token: Some(bearer.to_string()),
        },
    ));
    let handle = Arc::clone(&server)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start control plane");
    let base_url = format!("http://{}", handle.local_addr());

    // Enqueue a PR proof job on the control plane
    let enqueued = queue
        .enqueue(
            JobKind::PrProof,
            "acme/checkout-service",
            Some(77),
            "deadbeef77",
            &json!({
                "base_commit": "main",
                "triggering_actor": "dev-alice",
                "approving_actor": "rev-bob"
            })
            .to_string(),
        )
        .expect("enqueue job");

    // Configure an isolated ClusterAgentWorker with its own separate StateStore
    let work_dir = TempDir::new().expect("temp work dir");
    let fw_cfg = ForgewayConfig::named("checkout-service");

    let worker = ClusterAgentWorker::new(
        WorkerConfig {
            worker_id: "vpc-worker-slice7".to_string(),
            control_plane_origin: base_url.clone(),
            agent_bearer_token: bearer.to_string(),
            pinned_control_plane_pubkey_hex: job_signer.public_key_hex(),
            work_root: work_dir.path().to_path_buf(),
            forgeway_config: fw_cfg,
        },
        worker_receipt_signer,
        Arc::clone(&worker_state_store),
    )
    .expect("create worker");

    let outcome = worker
        .poll_and_execute_once()
        .await
        .expect("worker execution")
        .expect("expected claimed job outcome");
    assert!(outcome.envelope_verified);
    assert!(outcome.succeeded);
    assert_eq!(outcome.job_id, enqueued.job_id);
    let expected_receipt_id = outcome
        .receipt_id
        .clone()
        .expect("worker must mint DSSE receipt");

    let client = Client::builder(TokioExecutor::new()).build_http::<Full<Bytes>>();

    // Control plane `/api/v1/state` must reflect the worker's `result_summary`, `proof_runs`, and `audit_receipts`
    let state_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base_url}/api/v1/state"))
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(state_resp.status(), StatusCode::OK);
    let state_snap: ControlStateResponse =
        serde_json::from_slice(&state_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();

    assert_eq!(state_snap.completed_job_results.len(), 1);
    let reported = &state_snap.completed_job_results[0];
    assert_eq!(reported.job_id, enqueued.job_id);
    assert_eq!(reported.worker_id, "vpc-worker-slice7");
    assert_eq!(reported.result_summary["receipt_id"], expected_receipt_id);
    assert_eq!(reported.result_summary["repo"], "acme/checkout-service");
    assert_eq!(reported.result_summary["pr_number"], 77);
    assert_eq!(reported.result_summary["commit_sha"], "deadbeef77");
    assert!(reported.result_summary["decision"].is_object());

    // Control plane's own StateStore was populated from the worker's `result_summary`
    assert_eq!(state_snap.proof_runs.len(), 1);
    assert_eq!(state_snap.proof_runs[0].repo, "acme/checkout-service");
    assert_eq!(
        state_snap.proof_runs[0].receipt_id.as_deref(),
        Some(expected_receipt_id.as_str())
    );
    assert_eq!(state_snap.audit_receipts.len(), 1);
    assert_eq!(state_snap.audit_receipts[0].receipt_id, expected_receipt_id);
    assert!(
        verify_receipt(
            &state_snap.audit_receipts[0],
            &worker.receipt_public_key_hex()
        )
        .expect("verify shipped DSSE receipt"),
        "shipped DSSE receipt must verify cryptographically against worker public key"
    );

    // `/api/snapshot` exposes the worker's completed run, receipt, and succeeded job
    let snap_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base_url}/api/snapshot"))
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(snap_resp.status(), StatusCode::OK);
    let dash_snap: DashboardSnapshot =
        serde_json::from_slice(&snap_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(dash_snap.recent_runs.len(), 1);
    assert_eq!(dash_snap.recent_receipts.len(), 1);
    assert_eq!(dash_snap.queued_jobs.len(), 1);
    assert_eq!(dash_snap.queued_jobs[0].status, JobStatus::Succeeded);

    // `/api/v1/events?once=true` includes the worker's `result_summary` on `job.completed`
    let events_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base_url}/api/v1/events?once=true"))
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(events_resp.status(), StatusCode::OK);
    let events_raw = String::from_utf8(
        events_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    let events = parse_sse_events(&events_raw);
    let completed_ev = events
        .iter()
        .find(|e| e.event_type == "job.completed" && e.payload["job_id"] == enqueued.job_id)
        .expect("job.completed event in SSE replay");
    assert_eq!(
        completed_ev.payload["result_summary"]["receipt_id"],
        expected_receipt_id
    );

    handle.shutdown().await;
}
