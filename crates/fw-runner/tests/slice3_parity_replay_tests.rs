//! Slice 3 Runner Integration & Parity Proof Tests:
//! 1. Records a multi-step workflow using `ActionsStandinHandle` (`ACTIONS_ID_TOKEN_REQUEST_URL`,
//!    `ACTIONS_CACHE_URL`, `FORGEWAY_STANDIN_URL`), `RecordingHttpProxy` (`HTTP_PROXY` /
//!    `http_proxy`), and built-in `uses:` actions (`actions/checkout`, `actions/upload-artifact`,
//!    `actions/download-artifact`, emulated actions) against a live local upstream server, then
//!    shuts down the upstream server and replays the persisted `RecordedWorkflowBundle`
//!    deterministically offline.
//! 2. Records a FAILING workflow job (step exits non-zero after an upstream HTTP `500`), shuts
//!    down the upstream server, replays the bundle offline, and proves identical failure
//!    reproduction (matching exit code, step outcomes, and workspace digest).
//! 3. Verifies `ShadowMasker` scrubbing of recorded network exchanges and fail-closed HTTP `599`
//!    enforcement on unrecorded egress during replay.
//! 4. Verifies `actions/cache@*` hit/miss integration with `ACTIONS_CACHE_URL` and accurate
//!    `AppleVzLima` host detection (`detect_running_lima_vm` / `is_runtime_host_supported`).

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fs;
use std::net::SocketAddr;

use bytes::Bytes;
use fw_gate::ReceiptSigner;
use fw_runner::{
    detect_preferred_local_runtime, detect_running_lima_vm, is_runtime_host_supported,
    record_workflow_job_run, replay_recorded_workflow_job, resolve_effective_exec_runtime,
    IsolationRuntimeKind, IsolationRuntimeSpec, PinnedImageDigest, RecordedWorkflowBundle,
    WorkflowRecordRequest,
};
use http::{Request, Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

struct UpstreamServerHandle {
    addr: SocketAddr,
    hits: Arc<AtomicUsize>,
    stop_tx: Option<oneshot::Sender<()>>,
    join_handle: Option<tokio::task::JoinHandle<()>>,
}

impl UpstreamServerHandle {
    async fn stop(mut self) -> Arc<AtomicUsize> {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.await;
        }
        self.hits
    }
}

async fn spawn_local_upstream(
    routes: BTreeMap<String, (StatusCode, &'static str, &'static str)>,
) -> UpstreamServerHandle {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local upstream");
    let addr = listener.local_addr().expect("upstream local_addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = Arc::clone(&hits);
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();

    let join_handle = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { break };
                    let io = TokioIo::new(stream);
                    let routes = routes.clone();
                    let hits_conn = Arc::clone(&hits_bg);
                    tokio::spawn(async move {
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let routes = routes.clone();
                            let hits_req = Arc::clone(&hits_conn);
                            async move {
                                hits_req.fetch_add(1, Ordering::SeqCst);
                                let path = req.uri().path().to_string();
                                let resp = if let Some((status, ct, body)) = routes.get(&path) {
                                    Response::builder()
                                        .status(*status)
                                        .header("content-type", *ct)
                                        .body(Full::new(Bytes::from_static(body.as_bytes())))
                                        .unwrap()
                                } else {
                                    Response::builder()
                                        .status(StatusCode::NOT_FOUND)
                                        .header("content-type", "application/json")
                                        .body(Full::new(Bytes::from_static(br#"{"error":"not_found"}"#)))
                                        .unwrap()
                                };
                                Ok::<_, Infallible>(resp)
                            }
                        });
                        let _ = http1::Builder::new().serve_connection(io, svc).await;
                    });
                }
            }
        }
    });

    UpstreamServerHandle {
        addr,
        hits,
        stop_tx: Some(stop_tx),
        join_handle: Some(join_handle),
    }
}

#[tokio::test]
async fn records_oidc_cache_and_http_proxy_workflow_then_replays_offline_with_dead_upstream() {
    let routes = BTreeMap::from([(
        "/api/v1/release".to_string(),
        (
            StatusCode::OK,
            "application/json",
            r#"{"service":"forgeway-runner","release":"2026.12","parity":"verified"}"#,
        ),
    )]);
    let upstream = spawn_local_upstream(routes).await;
    let upstream_url = format!("http://{}/api/v1/release", upstream.addr);

    let temp = tempfile::tempdir().expect("tempdir");
    let record_ws = temp.path().join("record-ws");
    let record_snaps = temp.path().join("record-snaps");
    let bundle_path = temp.path().join("bundles/slice3-success.json");
    let replay_ws = temp.path().join("replay-ws");
    let replay_snaps = temp.path().join("replay-snaps");

    let workflow_yaml = format!(
        r#"
name: Slice 3 Parity Workflow
jobs:
  build-and-fetch:
    runs-on: ubuntu-latest
    steps:
      - id: checkout
        name: Checkout workspace
        uses: actions/checkout@v4
      - id: oidc
        name: Fetch and verify local OIDC JWT
        run: |
          mkdir -p dist
          test -n "$ACTIONS_ID_TOKEN_REQUEST_URL"
          test -n "$ACTIONS_ID_TOKEN_REQUEST_TOKEN"
          test -n "$FORGEWAY_STANDIN_URL"
          curl -sS -f "$FORGEWAY_STANDIN_URL/.well-known/jwks.json" > "$TMPDIR/fw_jwks_check.json"
          OIDC_JSON=$(curl -sS -f -H "Authorization: Bearer $ACTIONS_ID_TOKEN_REQUEST_TOKEN" "${{ACTIONS_ID_TOKEN_REQUEST_URL}}?audience=https%3A%2F%2Fforgeway.io%2Fci")
          printf '%s' "$OIDC_JSON" | python3 -c '
          import base64, json, sys
          data = json.load(sys.stdin)
          tok = data["value"]
          assert tok == data["token"]
          parts = tok.split(".")
          assert len(parts) == 3
          pad = "=" * (-len(parts[1]) % 4)
          claims = json.loads(base64.urlsafe_b64decode(parts[1] + pad))
          assert claims["aud"] == "https://forgeway.io/ci"
          print("aud=" + claims["aud"] + "|sha=" + claims["sha"])
          ' > dist/oidc-verified.txt
      - id: cache-roundtrip
        name: Store and retrieve entry via ACTIONS_CACHE_URL
        run: |
          test -n "$ACTIONS_CACHE_URL"
          curl -sS -f -X PUT -H "Authorization: Bearer $ACTIONS_RUNTIME_TOKEN" --data-binary "cached-cargo-index-v3" "${{ACTIONS_CACHE_URL}}/slice3-cache-key" > /dev/null
          curl -sS -f -H "Authorization: Bearer $ACTIONS_RUNTIME_TOKEN" "${{ACTIONS_CACHE_URL}}/slice3-cache-key" > dist/cache-value.txt
      - id: upstream-fetch
        name: Fetch upstream release metadata through HTTP_PROXY
        run: |
          test -n "$HTTP_PROXY"
          test -n "$http_proxy"
          curl -sS -f "{upstream_url}" > dist/upstream-release.json
      - id: upload-dist
        name: Upload release artifact
        uses: actions/upload-artifact@v4
        with:
          name: release-dist
          path: dist
      - id: download-dist
        name: Download release artifact
        uses: actions/download-artifact@v4
        with:
          name: release-dist
          path: restored-dist
"#
    );

    let image_digest = PinnedImageDigest::from_manifest_bytes(b"slice3-parity-image-v1");
    let runtime = IsolationRuntimeSpec::new(
        IsolationRuntimeKind::CloudHypervisor,
        image_digest,
        4,
        4096,
        true,
    )
    .expect("valid runtime spec");

    let signer = ReceiptSigner::from_seed_bytes([0x33u8; 32]);
    let commit_sha = "1234567890abcdef1234567890abcdef12345678";

    let (record_report, bundle) = record_workflow_job_run(
        &WorkflowRecordRequest {
            workflow_yaml,
            job_id: "build-and-fetch".to_string(),
            commit_sha: commit_sha.to_string(),
            runtime,
            inputs: BTreeMap::new(),
            env: BTreeMap::from([("BUILD_MODE".to_string(), "release".to_string())]),
            secrets: BTreeMap::new(),
            cache_entries: BTreeMap::new(),
            workspace_dir: record_ws.clone(),
            snapshot_root: record_snaps,
        },
        Some(&signer),
    )
    .await
    .expect("record workflow run");

    assert!(record_report.passed, "recorded job must pass");
    assert_eq!(record_report.steps.len(), 6);
    for step in &record_report.steps {
        assert_eq!(step.outcome, "success", "step `{}` failed", step.name);
        assert_eq!(step.exit_code, Some(0));
    }

    // Verify `recorded_network_exchanges` captured the upstream call (and NOT stand-in traffic).
    assert_eq!(bundle.recorded_network_exchanges.len(), 1);
    assert_eq!(bundle.recorded_network_exchanges[0].method, "GET");
    assert_eq!(
        bundle.recorded_network_exchanges[0].target_url,
        upstream_url
    );
    assert_eq!(bundle.recorded_network_exchanges[0].status, 200);

    // Verify artifacts were persisted and downloaded cleanly.
    assert_eq!(
        fs::read_to_string(record_ws.join("dist/oidc-verified.txt"))
            .unwrap()
            .trim(),
        format!("aud=https://forgeway.io/ci|sha={commit_sha}")
    );
    assert_eq!(
        fs::read_to_string(record_ws.join("dist/cache-value.txt")).unwrap(),
        "cached-cargo-index-v3"
    );
    assert_eq!(
        fs::read_to_string(record_ws.join("restored-dist/upstream-release.json")).unwrap(),
        r#"{"service":"forgeway-runner","release":"2026.12","parity":"verified"}"#
    );

    // Persist bundle to disk and reload.
    bundle.save_to_file(&bundle_path).expect("save bundle");
    let loaded = RecordedWorkflowBundle::load_from_file(&bundle_path).expect("load bundle");

    // Shut down upstream completely (joining its accept loop drops the TcpListener)
    // and verify offline replay never hits upstream (immune to ephemeral port reuse).
    let upstream_hits = upstream.stop().await;
    let hits_before_replay = upstream_hits.load(Ordering::SeqCst);
    assert_eq!(
        hits_before_replay, 1,
        "live recording must hit upstream once"
    );

    // Replay the saved bundle deterministically with the upstream server dead!
    let verification =
        replay_recorded_workflow_job(&loaded, &replay_ws, &replay_snaps, None, Some(&signer))
            .await
            .expect("offline replay");

    assert_eq!(
        upstream_hits.load(Ordering::SeqCst),
        hits_before_replay,
        "offline replay must not contact upstream"
    );

    assert!(verification.replay_report.passed);
    assert!(verification.step_count_matched);
    assert!(verification.step_outcomes_matched);
    assert!(verification.workspace_digest_matched);
    assert!(verification.slsa_subject_digest_matched);
    assert!(verification.deterministic_match);

    for rel in [
        "dist/oidc-verified.txt",
        "dist/cache-value.txt",
        "dist/upstream-release.json",
        "restored-dist/upstream-release.json",
        ".forgeway-artifacts/release-dist/upstream-release.json",
    ] {
        assert_eq!(
            fs::read(record_ws.join(rel)).expect("read record file"),
            fs::read(replay_ws.join(rel)).expect("read replay file"),
            "replayed file `{rel}` must be byte-identical"
        );
    }
}

#[tokio::test]
async fn records_failing_workflow_after_upstream_http_500_and_reproduces_failure_identically_offline(
) {
    let routes = BTreeMap::from([(
        "/api/v1/deploy".to_string(),
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "application/json",
            r#"{"error":"upstream_payment_gateway_timeout","code":"E_UPSTREAM_500"}"#,
        ),
    )]);
    let upstream = spawn_local_upstream(routes).await;
    let deploy_url = format!("http://{}/api/v1/deploy", upstream.addr);

    let temp = tempfile::tempdir().expect("tempdir");
    let record_ws = temp.path().join("fail-record-ws");
    let record_snaps = temp.path().join("fail-record-snaps");
    let bundle_path = temp.path().join("bundles/slice3-failing.json");
    let replay_ws = temp.path().join("fail-replay-ws");
    let replay_snaps = temp.path().join("fail-replay-snaps");

    let workflow_yaml = format!(
        r#"
name: Slice 3 Failing Deploy Reproduction
jobs:
  deploy:
    runs-on: ubuntu-latest
    steps:
      - id: checkout
        name: Checkout workspace
        uses: actions/checkout@v4
      - id: deploy-call
        name: Trigger upstream deploy endpoint
        run: |
          HTTP_CODE=$(curl -sS -o deploy-response.json -w "%{{http_code}}" "{deploy_url}")
          printf "%s" "$HTTP_CODE" > deploy-status.txt
          if [ "$HTTP_CODE" != "200" ]; then
            exit 42
          fi
      - id: post-deploy
        name: Post-deploy smoke test
        run: |
          echo "should-not-run" > post-deploy.txt
      - id: capture-diag
        name: Capture failure diagnostics
        if: failure()
        run: |
          printf "reproduced_http_%s" "$(cat deploy-status.txt)" > failure-diag.txt
"#
    );

    let image_digest = PinnedImageDigest::from_manifest_bytes(b"slice3-fail-image-v1");
    let runtime = IsolationRuntimeSpec::new(
        IsolationRuntimeKind::CloudHypervisor,
        image_digest,
        2,
        2048,
        true,
    )
    .expect("runtime spec");

    let signer = ReceiptSigner::from_seed_bytes([0x44u8; 32]);
    let commit_sha = "abcdef1234567890abcdef1234567890abcdef12";

    let (record_report, bundle) = record_workflow_job_run(
        &WorkflowRecordRequest {
            workflow_yaml,
            job_id: "deploy".to_string(),
            commit_sha: commit_sha.to_string(),
            runtime,
            inputs: BTreeMap::new(),
            env: BTreeMap::new(),
            secrets: BTreeMap::new(),
            cache_entries: BTreeMap::new(),
            workspace_dir: record_ws.clone(),
            snapshot_root: record_snaps,
        },
        Some(&signer),
    )
    .await
    .expect("record failing workflow");

    assert!(!record_report.passed, "recorded job must fail");
    assert_eq!(record_report.steps.len(), 4);
    assert_eq!(record_report.steps[0].outcome, "success");
    assert_eq!(record_report.steps[0].exit_code, Some(0));
    assert_eq!(record_report.steps[1].outcome, "failure");
    assert_eq!(record_report.steps[1].exit_code, Some(42));
    assert_eq!(record_report.steps[2].outcome, "skipped");
    assert_eq!(record_report.steps[2].exit_code, None);
    assert_eq!(record_report.steps[3].outcome, "success");
    assert_eq!(record_report.steps[3].exit_code, Some(0));

    assert_eq!(bundle.recorded_network_exchanges.len(), 1);
    assert_eq!(bundle.recorded_network_exchanges[0].status, 500);
    assert_eq!(bundle.recorded_network_exchanges[0].target_url, deploy_url);

    bundle
        .save_to_file(&bundle_path)
        .expect("save failing bundle");
    let loaded = RecordedWorkflowBundle::load_from_file(&bundle_path).expect("load failing bundle");

    // Stop upstream server completely before replaying the failure on a laptop!
    let upstream_hits = upstream.stop().await;
    let hits_before_replay = upstream_hits.load(Ordering::SeqCst);
    assert_eq!(
        hits_before_replay, 1,
        "live recording must hit upstream once"
    );

    let verification =
        replay_recorded_workflow_job(&loaded, &replay_ws, &replay_snaps, None, Some(&signer))
            .await
            .expect("replay failing workflow");

    assert_eq!(
        upstream_hits.load(Ordering::SeqCst),
        hits_before_replay,
        "offline failure replay must not contact upstream"
    );

    assert!(
        !verification.replay_report.passed,
        "replayed job must reproduce the failure identically"
    );
    assert!(verification.step_count_matched);
    assert!(verification.step_outcomes_matched);
    assert!(verification.workspace_digest_matched);
    assert!(verification.slsa_subject_digest_matched);
    assert!(verification.deterministic_match);

    assert_eq!(verification.replay_report.steps[1].outcome, "failure");
    assert_eq!(verification.replay_report.steps[1].exit_code, Some(42));
    assert_eq!(verification.replay_report.steps[2].outcome, "skipped");
    assert_eq!(verification.replay_report.steps[3].outcome, "success");
    assert!(!replay_ws.join("post-deploy.txt").exists());
    assert_eq!(
        fs::read_to_string(replay_ws.join("deploy-status.txt")).unwrap(),
        "500"
    );
    assert_eq!(
        fs::read_to_string(replay_ws.join("deploy-response.json")).unwrap(),
        r#"{"error":"upstream_payment_gateway_timeout","code":"E_UPSTREAM_500"}"#
    );
    assert_eq!(
        fs::read_to_string(replay_ws.join("failure-diag.txt")).unwrap(),
        "reproduced_http_500"
    );
}

#[tokio::test]
async fn replay_stub_fails_closed_with_599_on_unrecorded_egress_and_scrubs_recorded_secrets() {
    let raw_gh_secret = "ghp_1234567890abcdefghijklmnopqrstuvwx";
    let routes = BTreeMap::from([(
        "/api/v1/secret-leak".to_string(),
        (
            StatusCode::OK,
            "application/json",
            r#"{"token":"ghp_1234567890abcdefghijklmnopqrstuvwx","ok":true}"#,
        ),
    )]);
    let upstream = spawn_local_upstream(routes).await;
    let secret_url = format!("http://{}/api/v1/secret-leak", upstream.addr);
    let unrecorded_url = format!("http://{}/api/v1/never-recorded", upstream.addr);

    let temp = tempfile::tempdir().expect("tempdir");
    let record_ws = temp.path().join("sec-rec-ws");
    let record_snaps = temp.path().join("sec-rec-snaps");
    let bundle_path = temp.path().join("bundles/sec-bundle.json");
    let replay_ws = temp.path().join("sec-rep-ws");
    let replay_snaps = temp.path().join("sec-rep-snaps");

    let workflow_yaml = format!(
        r#"
name: Secret Scrub and 599 Sealed Egress
jobs:
  check:
    runs-on: ubuntu-latest
    steps:
      - id: fetch-secret-endpoint
        name: Call recorded endpoint
        run: |
          curl -sS -f "{secret_url}" > /dev/null
      - id: conditional-unrecorded
        name: Attempt unrecorded egress only when requested
        if: ${{{{ env.TRIGGER_UNRECORDED == '1' }}}}
        run: |
          CODE=$(curl -sS -o unrecorded-body.json -w "%{{http_code}}" "{unrecorded_url}")
          printf "%s" "$CODE" > unrecorded-status.txt
"#
    );

    let image_digest = PinnedImageDigest::from_manifest_bytes(b"slice3-sec-image-v1");
    let runtime =
        IsolationRuntimeSpec::new(IsolationRuntimeKind::HostCow, image_digest, 2, 1024, true)
            .expect("runtime spec");

    let (_, mut bundle) = record_workflow_job_run(
        &WorkflowRecordRequest {
            workflow_yaml,
            job_id: "check".to_string(),
            commit_sha: "deadbeef12345678".to_string(),
            runtime,
            inputs: BTreeMap::new(),
            env: BTreeMap::from([("TRIGGER_UNRECORDED".to_string(), "0".to_string())]),
            secrets: BTreeMap::new(),
            cache_entries: BTreeMap::new(),
            workspace_dir: record_ws,
            snapshot_root: record_snaps,
        },
        None,
    )
    .await
    .expect("record secret scrub workflow");

    upstream.stop().await;

    // Persist bundle and assert ZERO raw secrets leaked into `recorded_network_exchanges` JSON!
    bundle.save_to_file(&bundle_path).expect("save bundle");
    let raw_json = fs::read_to_string(&bundle_path).expect("read bundle JSON");
    assert!(
        !raw_json.contains(raw_gh_secret),
        "RecordedWorkflowBundle must scrub raw secrets from recorded_network_exchanges"
    );

    // Enable the unrecorded step during replay and verify the replay stub fails closed with 599!
    bundle
        .safe_env
        .insert("TRIGGER_UNRECORDED".to_string(), "1".to_string());
    let verification = replay_recorded_workflow_job(&bundle, &replay_ws, &replay_snaps, None, None)
        .await
        .expect("replay with unrecorded egress probe");

    assert!(verification.replay_report.passed);
    assert_eq!(
        fs::read_to_string(replay_ws.join("unrecorded-status.txt")).unwrap(),
        "599"
    );
    let body = fs::read_to_string(replay_ws.join("unrecorded-body.json")).unwrap();
    assert!(
        body.contains("forgeway_network_sealed_unrecorded_egress"),
        "expected sealed egress error body, got: {body}"
    );
}

#[tokio::test]
async fn builtin_actions_cache_hits_and_lima_runtime_detection_match_host() {
    let temp = tempfile::tempdir().expect("tempdir");
    let ws = temp.path().join("cache-ws");
    let snaps = temp.path().join("cache-snaps");

    let workflow_yaml = r#"
name: Builtin Cache Action Parity
jobs:
  cache-test:
    runs-on: ubuntu-latest
    steps:
      - id: checkout
        uses: actions/checkout@v4
      - id: seed-file
        run: |
          mkdir -p target-cache
          printf "compiled-object-v1" > target-cache/artifact.bin
      - id: cache-save
        uses: actions/cache/save@v4
        with:
          key: slice3-bin-cache-v1
          path: target-cache/artifact.bin
      - id: wipe-file
        run: |
          rm -rf target-cache
      - id: cache-restore
        uses: actions/cache@v4
        with:
          key: slice3-bin-cache-v1
          path: target-cache/artifact.bin
      - id: verify-restored
        run: |
          test "$(cat target-cache/artifact.bin)" = "compiled-object-v1"
"#;

    let digest = PinnedImageDigest::from_manifest_bytes(b"slice3-cache-action-v1");
    let runtime =
        IsolationRuntimeSpec::new(IsolationRuntimeKind::HostCow, digest.clone(), 2, 1024, true)
            .expect("runtime");

    let (report, bundle) = record_workflow_job_run(
        &WorkflowRecordRequest {
            workflow_yaml: workflow_yaml.to_string(),
            job_id: "cache-test".to_string(),
            commit_sha: "cafebabe12345678".to_string(),
            runtime,
            inputs: BTreeMap::new(),
            env: BTreeMap::new(),
            secrets: BTreeMap::new(),
            cache_entries: BTreeMap::new(),
            workspace_dir: ws.clone(),
            snapshot_root: snaps,
        },
        None,
    )
    .await
    .expect("record cache action workflow");

    assert!(report.passed);
    assert_eq!(
        fs::read_to_string(ws.join("target-cache/artifact.bin")).unwrap(),
        "compiled-object-v1"
    );

    let replay_ws = temp.path().join("cache-replay-ws");
    let replay_snaps = temp.path().join("cache-replay-snaps");
    let replay_ver = replay_recorded_workflow_job(&bundle, &replay_ws, &replay_snaps, None, None)
        .await
        .expect("replay cache action workflow");
    assert!(replay_ver.deterministic_match);

    // Verify Lima VM detection & host_supported accuracy.
    assert!(is_runtime_host_supported(IsolationRuntimeKind::HostCow));
    let lima_running = detect_running_lima_vm();
    let lima_supported = is_runtime_host_supported(IsolationRuntimeKind::AppleVzLima);
    assert_eq!(
        lima_supported,
        cfg!(target_os = "macos") && lima_running.is_some()
    );

    let lima_spec =
        IsolationRuntimeSpec::new(IsolationRuntimeKind::AppleVzLima, digest, 4, 4096, true)
            .expect("lima spec");
    let resolved = resolve_effective_exec_runtime(&lima_spec);
    if lima_supported {
        assert_eq!(resolved.kind, IsolationRuntimeKind::AppleVzLima);
    } else {
        assert_eq!(resolved.kind, detect_preferred_local_runtime());
        // Recording a workflow requesting `AppleVzLima` without a running Lima VM must resolve
        // to the real host runtime (`detect_preferred_local_runtime`) rather than falsely
        // claiming `AppleVzLima` in the recorded bundle.
        let lima_yaml = r#"
name: lima-honest-runtime
on: [push]
jobs:
  check:
    runs-on: macos-latest
    steps:
      - name: probe
        run: echo honest-runtime-check
"#;
        let lima_ws = temp.path().join("lima-fail-closed-ws");
        let lima_snaps = temp.path().join("lima-fail-closed-snaps");
        fs::create_dir_all(&lima_ws).unwrap();
        let (rep, bundle) = record_workflow_job_run(
            &WorkflowRecordRequest {
                workflow_yaml: lima_yaml.to_string(),
                job_id: "check".to_string(),
                commit_sha: "abc1234".to_string(),
                runtime: lima_spec,
                inputs: BTreeMap::new(),
                env: BTreeMap::new(),
                secrets: BTreeMap::new(),
                cache_entries: BTreeMap::new(),
                workspace_dir: lima_ws,
                snapshot_root: lima_snaps,
            },
            None,
        )
        .await
        .expect("record with resolved runtime");
        assert!(rep.passed);
        assert_eq!(
            bundle.runtime.kind,
            IsolationRuntimeKind::AppleVzLima,
            "requested runtime spec is preserved in bundle.runtime"
        );
        assert_eq!(
            bundle.executed_runtime,
            Some(detect_preferred_local_runtime()),
            "recorded bundle must attest the actual host runtime executed rather than claiming AppleVzLima"
        );
    }
}
