//! Stateful Model-Based Testing (MBT) suites for `mf-runner`:
//!
//! 1. `ReapiCache` (CAS + SQLite WAL ActionCache) & `RecordingHttpProxy` State Machine:
//!    Executes randomized sequences of CAS uploads (single & batch), fetches (`GET`/`HEAD`),
//!    `findMissingBlobs`, ActionCache `PUT`/`GET`, digest/size tamper checks, on-disk blob
//!    corruption & self-healing re-upload, untrusted PR `403` isolation, and full server
//!    restart/persistence reload against a live local REAPI server (`127.0.0.1:0` + real SQLite),
//!    verified step-by-step against an independent `ReapiCacheOracle`.
//!    Also verifies `RecordingHttpProxy` live capture, deterministic replay hits after upstream
//!    shutdown, and fail-closed unrecorded misses against `RecordingProxyOracle`.
//!
//! 2. `WorkflowExecutor` CoW Step-Snapshot & Mid-Job Resume State Machine:
//!    Generates randomized multi-step shell workflows (passing steps, failing step at index `k`,
//!    `continue_on_error`, `if: always()` / `if: failure()`, and host secret env scrubbing) and
//!    verifies CoW step-snapshot creation, host secret scrubbing in step logs, failure halt,
//!    SLSA v1.0 provenance DSSE signing, and mid-job resume from step `k` (with workspace
//!    tampering before resume to prove snapshot restoration) against `ExecutorStateOracle`.

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::fs;
use std::sync::{Arc, Mutex, Once};

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_gate::ReceiptSigner;
use mf_protocol::sha256_hex;
use mf_runner::{
    execute_workflow_job, verify_slsa_provenance, BatchUpdateBlobRequestEntry,
    BatchUpdateBlobsRequest, FindMissingBlobsRequest, FindMissingBlobsResponse, JobSpec,
    ReapiActionResult, ReapiCacheConfig, ReapiCacheServer, ReapiDigest, ReapiOutputFile,
    RecordingHttpProxy, RunnerError, StepSpec, WorkflowSpec, UNTRUSTED_TRIGGER_HEADER,
};
use proptest::prelude::*;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

// ===========================================================================
// MBT 1: ReapiCache (CAS + SQLite ActionCache) State Machine
// ===========================================================================

#[derive(Debug, Clone)]
enum ReapiOp {
    PutCasValid {
        blob_idx: usize,
        untrusted: bool,
    },
    PutCasTamperedHash {
        blob_idx: usize,
    },
    PutCasWrongSize {
        blob_idx: usize,
    },
    BatchUpdateCas {
        blob_indices: Vec<usize>,
        untrusted: bool,
    },
    GetCas {
        blob_idx: usize,
        head_only: bool,
    },
    FindMissing {
        blob_indices: Vec<usize>,
    },
    PutAc {
        instance_idx: usize,
        action_idx: usize,
        output_blob_indices: Vec<usize>,
        exit_code: i32,
        untrusted: bool,
    },
    GetAc {
        instance_idx: usize,
        action_idx: usize,
    },
    CorruptBlobOnDisk {
        blob_idx: usize,
    },
    RestartServer {
        read_only: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OracleBlobState {
    Valid(Vec<u8>),
    CorruptedOnDisk,
}

#[derive(Debug, Default)]
struct ReapiCacheOracle {
    blobs: BTreeMap<String, OracleBlobState>,
    action_cache: BTreeMap<(String, String, usize), ReapiActionResult>,
    read_only: bool,
}

impl ReapiCacheOracle {
    fn blob_is_valid(&self, hash: &str) -> bool {
        matches!(self.blobs.get(hash), Some(OracleBlobState::Valid(_)))
    }

    fn blob_is_corrupted(&self, hash: &str) -> bool {
        matches!(self.blobs.get(hash), Some(OracleBlobState::CorruptedOnDisk))
    }

    fn expected_ac_get(
        &self,
        instance: &str,
        hash: &str,
        size: usize,
    ) -> Option<&ReapiActionResult> {
        let entry = self
            .action_cache
            .get(&(instance.to_string(), hash.to_string(), size))?;
        for out in &entry.output_files {
            if !self.blob_is_valid(&out.digest.hash) {
                return None;
            }
        }
        if let Some(ref d) = entry.stdout_digest {
            if !self.blob_is_valid(&d.hash) {
                return None;
            }
        }
        if let Some(ref d) = entry.stderr_digest {
            if !self.blob_is_valid(&d.hash) {
                return None;
            }
        }
        Some(entry)
    }
}

fn arb_reapi_op() -> impl Strategy<Value = ReapiOp> {
    prop_oneof![
        4 => (0usize..6, any::<bool>()).prop_map(|(blob_idx, untrusted)| ReapiOp::PutCasValid {
            blob_idx,
            untrusted,
        }),
        2 => (0usize..6).prop_map(|blob_idx| ReapiOp::PutCasTamperedHash { blob_idx }),
        2 => (0usize..6).prop_map(|blob_idx| ReapiOp::PutCasWrongSize { blob_idx }),
        2 => (prop::collection::vec(0usize..6, 1..=3), any::<bool>()).prop_map(
            |(blob_indices, untrusted)| ReapiOp::BatchUpdateCas {
                blob_indices,
                untrusted,
            }
        ),
        3 => (0usize..6, any::<bool>()).prop_map(|(blob_idx, head_only)| ReapiOp::GetCas {
            blob_idx,
            head_only,
        }),
        2 => prop::collection::vec(0usize..6, 1..=4)
            .prop_map(|blob_indices| ReapiOp::FindMissing { blob_indices }),
        4 => (
            0usize..2,
            0usize..4,
            prop::collection::vec(0usize..6, 0..=2),
            prop_oneof![Just(0i32), Just(1i32)],
            any::<bool>(),
        )
            .prop_map(
                |(instance_idx, action_idx, output_blob_indices, exit_code, untrusted)| {
                    ReapiOp::PutAc {
                        instance_idx,
                        action_idx,
                        output_blob_indices,
                        exit_code,
                        untrusted,
                    }
                }
            ),
        3 => (0usize..2, 0usize..4).prop_map(|(instance_idx, action_idx)| ReapiOp::GetAc {
            instance_idx,
            action_idx,
        }),
        2 => (0usize..6).prop_map(|blob_idx| ReapiOp::CorruptBlobOnDisk { blob_idx }),
        2 => any::<bool>().prop_map(|read_only| ReapiOp::RestartServer { read_only }),
    ]
}

fn make_blob_pool() -> Vec<(Vec<u8>, ReapiDigest)> {
    (0..6)
        .map(|i| {
            let bytes = format!("makefast-reapi-mbt-blob-payload-{i:02}-v1").into_bytes();
            let digest = ReapiDigest {
                hash: sha256_hex(&bytes),
                size_bytes: bytes.len() as u64,
            };
            (bytes, digest)
        })
        .collect()
}

fn make_action_keys() -> Vec<(String, usize)> {
    (0..4)
        .map(|i| {
            let payload = format!("makefast-bazel-action-key-{i}");
            (sha256_hex(payload.as_bytes()), payload.len())
        })
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    #[test]
    fn mbt_reapi_cache_cas_ac_persistence_and_integrity_state_machine(
        ops in prop::collection::vec(arb_reapi_op(), 8..=22)
    ) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        rt.block_on(async move {
            let tmp = TempDir::new().expect("tempdir");
            let cache_root = tmp.path().join("reapi-mbt-store");
            let blobs = make_blob_pool();
            let actions = make_action_keys();
            let instances = ["ci-main", "ci/sub/instance"];

            let mut handle = ReapiCacheServer::new(ReapiCacheConfig::new(&cache_root))
                .start("127.0.0.1:0".parse().unwrap())
                .await
                .expect("start ReapiCacheServer");
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let mut oracle = ReapiCacheOracle::default();

            for op in ops {
                let base = handle.base_url();
                match op {
                    ReapiOp::PutCasValid { blob_idx, untrusted } => {
                        let (data, digest) = &blobs[blob_idx];
                        let mut req = client
                            .put(format!("{base}/v2/{}/cas/{}/{}", instances[0], digest.hash, digest.size_bytes))
                            .body(data.clone());
                        if untrusted {
                            req = req.header(UNTRUSTED_TRIGGER_HEADER, "true");
                        }
                        let resp = req.send().await.expect("PUT cas");
                        if oracle.read_only || untrusted {
                            assert_eq!(resp.status(), StatusCode::FORBIDDEN);
                        } else {
                            assert_eq!(resp.status(), StatusCode::OK);
                            oracle.blobs.insert(digest.hash.clone(), OracleBlobState::Valid(data.clone()));
                        }
                    }

                    ReapiOp::PutCasTamperedHash { blob_idx } => {
                        let (data, digest) = &blobs[blob_idx];
                        let mut tampered = data.clone();
                        tampered[0] ^= 0xff;
                        let resp = client
                            .put(format!("{base}/v2/{}/cas/{}/{}", instances[0], digest.hash, digest.size_bytes))
                            .body(tampered)
                            .send()
                            .await
                            .expect("PUT cas tampered");
                        if oracle.read_only {
                            assert_eq!(resp.status(), StatusCode::FORBIDDEN);
                        } else {
                            assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
                        }
                    }

                    ReapiOp::PutCasWrongSize { blob_idx } => {
                        let (data, digest) = &blobs[blob_idx];
                        let resp = client
                            .put(format!("{base}/v2/{}/cas/{}/{}", instances[0], digest.hash, digest.size_bytes + 1))
                            .body(data.clone())
                            .send()
                            .await
                            .expect("PUT cas wrong size");
                        if oracle.read_only {
                            assert_eq!(resp.status(), StatusCode::FORBIDDEN);
                        } else {
                            assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
                        }
                    }

                    ReapiOp::BatchUpdateCas { blob_indices, untrusted } => {
                        let requests: Vec<BatchUpdateBlobRequestEntry> = blob_indices
                            .iter()
                            .map(|&idx| {
                                let (data, digest) = &blobs[idx];
                                BatchUpdateBlobRequestEntry {
                                    digest: digest.clone(),
                                    data_base64: BASE64_STANDARD.encode(data),
                                }
                            })
                            .collect();
                        let mut req = client
                            .post(format!("{base}/v2/{}/cas:batchUpdateBlobs", instances[0]))
                            .json(&BatchUpdateBlobsRequest { requests });
                        if untrusted {
                            req = req.header(UNTRUSTED_TRIGGER_HEADER, "true");
                        }
                        let resp = req.send().await.expect("POST batchUpdateBlobs");
                        if oracle.read_only || untrusted {
                            assert_eq!(resp.status(), StatusCode::FORBIDDEN);
                        } else {
                            assert_eq!(resp.status(), StatusCode::OK);
                            for idx in blob_indices {
                                let (data, digest) = &blobs[idx];
                                oracle.blobs.insert(digest.hash.clone(), OracleBlobState::Valid(data.clone()));
                            }
                        }
                    }

                    ReapiOp::GetCas { blob_idx, head_only } => {
                        let (_, digest) = &blobs[blob_idx];
                        let url = format!("{base}/v2/{}/cas/{}/{}", instances[0], digest.hash, digest.size_bytes);
                        let resp = if head_only {
                            client.head(&url).send().await.expect("HEAD cas")
                        } else {
                            client.get(&url).send().await.expect("GET cas")
                        };

                        match oracle.blobs.get(&digest.hash) {
                            Some(OracleBlobState::Valid(expected_bytes)) => {
                                assert_eq!(resp.status(), StatusCode::OK);
                                if head_only {
                                    let cl = resp
                                        .headers()
                                        .get("content-length")
                                        .expect("content-length")
                                        .to_str()
                                        .unwrap();
                                    assert_eq!(cl, expected_bytes.len().to_string());
                                } else {
                                    let got = resp.bytes().await.expect("read cas body");
                                    assert_eq!(got.as_ref(), expected_bytes.as_slice());
                                }
                            }
                            Some(OracleBlobState::CorruptedOnDisk) => {
                                assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
                            }
                            None => {
                                assert_eq!(resp.status(), StatusCode::NOT_FOUND);
                            }
                        }
                    }

                    ReapiOp::FindMissing { blob_indices } => {
                        let query_digests: Vec<ReapiDigest> = blob_indices
                            .iter()
                            .map(|&idx| blobs[idx].1.clone())
                            .collect();
                        let resp = client
                            .post(format!("{base}/v2/{}/cas:findMissingBlobs", instances[0]))
                            .json(&FindMissingBlobsRequest {
                                blob_digests: query_digests.clone(),
                            })
                            .send()
                            .await
                            .expect("POST findMissingBlobs");
                        assert_eq!(resp.status(), StatusCode::OK);
                        let body: FindMissingBlobsResponse = resp.json().await.expect("parse findMissingBlobs");

                        let mut seen = BTreeSet::new();
                        let expected_missing: Vec<ReapiDigest> = query_digests
                            .into_iter()
                            .filter(|d| seen.insert((d.hash.clone(), d.size_bytes)))
                            .filter(|d| !oracle.blob_is_valid(&d.hash))
                            .collect();
                        assert_eq!(body.missing_blob_digests, expected_missing);
                    }

                    ReapiOp::PutAc {
                        instance_idx,
                        action_idx,
                        output_blob_indices,
                        exit_code,
                        untrusted,
                    } => {
                        let instance = instances[instance_idx];
                        let (action_hash, action_size) = &actions[action_idx];
                        let output_files: Vec<ReapiOutputFile> = output_blob_indices
                            .iter()
                            .enumerate()
                            .map(|(n, &b_idx)| ReapiOutputFile {
                                path: format!("out/file_{n}.bin"),
                                digest: blobs[b_idx].1.clone(),
                                is_executable: n == 0,
                            })
                            .collect();
                        let ar = ReapiActionResult {
                            output_files,
                            exit_code,
                            stdout_digest: None,
                            stderr_digest: None,
                            stdout_raw_base64: None,
                            stderr_raw_base64: None,
                        };
                        let mut req = client
                            .put(format!("{base}/v2/{instance}/ac/{action_hash}/{action_size}"))
                            .json(&ar);
                        if untrusted {
                            req = req.header(UNTRUSTED_TRIGGER_HEADER, "true");
                        }
                        let resp = req.send().await.expect("PUT ac");

                        if oracle.read_only || untrusted {
                            assert_eq!(resp.status(), StatusCode::FORBIDDEN);
                        } else {
                            // Server checks digests in order: first missing -> 400, first corrupted -> 500.
                            let mut expected_status = StatusCode::OK;
                            for out in &ar.output_files {
                                if oracle.blob_is_corrupted(&out.digest.hash) {
                                    expected_status = StatusCode::INTERNAL_SERVER_ERROR;
                                    break;
                                } else if !oracle.blob_is_valid(&out.digest.hash) {
                                    expected_status = StatusCode::BAD_REQUEST;
                                    break;
                                }
                            }
                            assert_eq!(resp.status(), expected_status);
                            if expected_status == StatusCode::OK {
                                oracle.action_cache.insert(
                                    (instance.to_string(), action_hash.clone(), *action_size),
                                    ar,
                                );
                            }
                        }
                    }

                    ReapiOp::GetAc { instance_idx, action_idx } => {
                        let instance = instances[instance_idx];
                        let (action_hash, action_size) = &actions[action_idx];
                        let resp = client
                            .get(format!("{base}/v2/{instance}/ac/{action_hash}/{action_size}"))
                            .send()
                            .await
                            .expect("GET ac");

                        match oracle.expected_ac_get(instance, action_hash, *action_size) {
                            Some(expected_ar) => {
                                assert_eq!(resp.status(), StatusCode::OK);
                                let got: ReapiActionResult = resp.json().await.expect("parse AC JSON");
                                assert_eq!(&got, expected_ar);
                            }
                            None => {
                                assert_eq!(resp.status(), StatusCode::NOT_FOUND);
                            }
                        }
                    }

                    ReapiOp::CorruptBlobOnDisk { blob_idx } => {
                        let (data, digest) = &blobs[blob_idx];
                        if oracle.blobs.contains_key(&digest.hash) {
                            let mut bad = data.clone();
                            bad[0] ^= 0xaa;
                            fs::write(handle.cas_blob_path(&digest.hash), &bad)
                                .expect("corrupt blob on disk");
                            oracle.blobs.insert(digest.hash.clone(), OracleBlobState::CorruptedOnDisk);
                        }
                    }

                    ReapiOp::RestartServer { read_only } => {
                        handle.shutdown().await;
                        handle = ReapiCacheServer::new(
                            ReapiCacheConfig::new(&cache_root).with_read_only_for_untrusted(read_only),
                        )
                        .start("127.0.0.1:0".parse().unwrap())
                        .await
                        .expect("restart ReapiCacheServer");
                        oracle.read_only = read_only;
                    }
                }
            }

            handle.shutdown().await;
        });
    }
}

// ===========================================================================
// MBT 1b: RecordingHttpProxy Live Capture & Offline Replay State Machine
// ===========================================================================

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    #[test]
    fn mbt_recording_http_proxy_capture_and_offline_replay_state_machine(
        live_ops in prop::collection::vec((0usize..5, 1u8..=4), 2..=8),
        replay_queries in prop::collection::vec(0usize..7, 3..=8),
    ) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        rt.block_on(async move {
            // Dynamic upstream whose response version can change between requests;
            // RecordingHttpProxy must cache the FIRST recorded response for each (method, URL).
            let version_map: Arc<Mutex<BTreeMap<String, u8>>> = Arc::new(Mutex::new(BTreeMap::new()));
            let vmap_srv = Arc::clone(&version_map);

            let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let upstream_addr = upstream_listener.local_addr().unwrap();
            let (up_stop_tx, mut up_stop_rx) = oneshot::channel::<()>();

            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = &mut up_stop_rx => break,
                        accepted = upstream_listener.accept() => {
                            let Ok((stream, _)) = accepted else { break };
                            let io = TokioIo::new(stream);
                            let vm = Arc::clone(&vmap_srv);
                            tokio::spawn(async move {
                                let svc = service_fn(move |req: Request<Incoming>| {
                                    let vm = Arc::clone(&vm);
                                    async move {
                                        let path = req.uri().path().to_string();
                                        let ver = *vm.lock().unwrap().get(&path).unwrap_or(&0);
                                        let body = format!("{{\"path\":\"{path}\",\"version\":{ver}}}");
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

            let recorder = RecordingHttpProxy::new(false).with_allow_loopback_upstream(true);
            let rec_handle = recorder.start("127.0.0.1:0".parse().unwrap()).await.unwrap();
            let client = reqwest::Client::builder().no_proxy().build().unwrap();

            // Oracle maps target_url -> first recorded body
            let mut oracle_recorded: BTreeMap<String, String> = BTreeMap::new();

            for (path_idx, ver) in live_ops {
                let path = format!("/pkg/item-{path_idx}");
                let target_url = format!("http://{upstream_addr}{path}");
                version_map.lock().unwrap().insert(path.clone(), ver);

                let resp = client
                    .get(rec_handle.base_url())
                    .header("X-Makefast-Target-Url", &target_url)
                    .send()
                    .await
                    .expect("live proxy fetch");
                assert_eq!(resp.status(), StatusCode::OK);

                let replay_hdr = resp
                    .headers()
                    .get("x-makefast-proxy-replay")
                    .expect("replay header")
                    .to_str()
                    .unwrap()
                    .to_string();
                let body = resp.text().await.expect("body text");

                if let Some(expected_body) = oracle_recorded.get(&target_url) {
                    assert_eq!(replay_hdr, "hit");
                    assert_eq!(&body, expected_body);
                } else {
                    assert_eq!(replay_hdr, "recorded");
                    let expected_body = format!("{{\"path\":\"{path}\",\"version\":{ver}}}");
                    assert_eq!(body, expected_body);
                    oracle_recorded.insert(target_url, expected_body);
                }
            }

            let exported = recorder.export_recordings();
            assert_eq!(exported.len(), oracle_recorded.len());

            // Shut down upstream completely and replay offline.
            let _ = up_stop_tx.send(());
            rec_handle.shutdown().await;

            let offline_proxy = RecordingHttpProxy::from_recordings(exported);
            let replay_handle = offline_proxy
                .start("127.0.0.1:0".parse().unwrap())
                .await
                .unwrap();

            for path_idx in replay_queries {
                let path = format!("/pkg/item-{path_idx}");
                let target_url = format!("http://{upstream_addr}{path}");
                let resp = client
                    .get(replay_handle.base_url())
                    .header("X-Makefast-Target-Url", &target_url)
                    .send()
                    .await
                    .expect("offline replay fetch");

                if let Some(expected_body) = oracle_recorded.get(&target_url) {
                    assert_eq!(resp.status(), StatusCode::OK);
                    assert_eq!(
                        resp.headers()
                            .get("x-makefast-proxy-replay")
                            .unwrap()
                            .to_str()
                            .unwrap(),
                        "hit"
                    );
                    assert_eq!(resp.text().await.unwrap(), *expected_body);
                } else {
                    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
                }
            }

            replay_handle.shutdown().await;
        });
    }
}

// ===========================================================================
// MBT 2: WorkflowExecutor CoW Step-Snapshot & Mid-Job Resume State Machine
// ===========================================================================

static HOST_SECRET_INIT: Once = Once::new();
const HOST_SECRET_ENV_KEY: &str = "MF_RUNNER_MBT_SECRET_TOKEN";
const HOST_SECRET_ENV_VAL: &str = "ghp_mbt_super_secret_must_never_leak_998877";

fn ensure_host_secret_env_present() {
    HOST_SECRET_INIT.call_once(|| {
        std::env::set_var(HOST_SECRET_ENV_KEY, HOST_SECRET_ENV_VAL);
    });
}

#[derive(Debug, Clone)]
enum StepBehavior {
    PassWriteMarker,
    Fail { continue_on_error: bool },
    AlwaysPassWriteMarker,
    OnFailureWriteMarker,
}

#[derive(Debug, Clone)]
struct GeneratedStep {
    behavior: StepBehavior,
}

#[derive(Debug, Clone)]
struct ExpectedStepOutcome {
    step_index: usize,
    outcome: String,
    exit_code: Option<i32>,
    snapshot_files: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Default)]
struct ExecutorStateOracle {
    job_failed: bool,
    expected_results: Vec<ExpectedStepOutcome>,
    /// Current workspace files
    workspace_files: BTreeMap<String, String>,
    /// Snapshots stored per executed step index
    snapshots: BTreeMap<usize, BTreeMap<String, String>>,
}

impl ExecutorStateOracle {
    fn simulate_run(&mut self, steps: &[GeneratedStep], start_step: usize) -> bool {
        self.expected_results.clear();
        self.job_failed = false;

        if start_step > 0 {
            if let Some(snap) = (0..start_step)
                .rev()
                .find_map(|idx| self.snapshots.get(&idx))
            {
                self.workspace_files = snap.clone();
            }
        }

        for (idx, step) in steps.iter().enumerate().skip(start_step) {
            let should_run = match step.behavior {
                StepBehavior::AlwaysPassWriteMarker => true,
                StepBehavior::OnFailureWriteMarker => self.job_failed,
                StepBehavior::PassWriteMarker | StepBehavior::Fail { .. } => !self.job_failed,
            };

            if !should_run {
                self.expected_results.push(ExpectedStepOutcome {
                    step_index: idx,
                    outcome: "skipped".to_string(),
                    exit_code: None,
                    snapshot_files: None,
                });
                continue;
            }

            let marker_name = format!("step_{idx}.txt");
            match step.behavior {
                StepBehavior::PassWriteMarker
                | StepBehavior::AlwaysPassWriteMarker
                | StepBehavior::OnFailureWriteMarker => {
                    self.workspace_files
                        .insert(marker_name, format!("ok-{idx}:scrubbed\n"));
                    self.snapshots.insert(idx, self.workspace_files.clone());
                    self.expected_results.push(ExpectedStepOutcome {
                        step_index: idx,
                        outcome: "success".to_string(),
                        exit_code: Some(0),
                        snapshot_files: Some(self.workspace_files.clone()),
                    });
                }
                StepBehavior::Fail { continue_on_error } => {
                    self.workspace_files
                        .insert(marker_name, format!("fail-{idx}:scrubbed\n"));
                    self.snapshots.insert(idx, self.workspace_files.clone());
                    if !continue_on_error {
                        self.job_failed = true;
                    }
                    self.expected_results.push(ExpectedStepOutcome {
                        step_index: idx,
                        outcome: "failure".to_string(),
                        exit_code: Some(7),
                        snapshot_files: Some(self.workspace_files.clone()),
                    });
                }
            }
        }

        !self.job_failed
    }
}

fn build_workflow_spec(steps: &[GeneratedStep]) -> WorkflowSpec {
    let mut job_steps = Vec::with_capacity(steps.len());
    for (idx, st) in steps.iter().enumerate() {
        let marker = format!("step_{idx}.txt");
        // Verify host secret env var is NOT visible in the shell step; if it were, write it
        // into the marker file so the assertion immediately catches any secret leak.
        let secret_probe = format!(
            "if [ -n \"${{{HOST_SECRET_ENV_KEY}:-}}\" ]; then echo \"LEAK:${HOST_SECRET_ENV_KEY}\" > {marker}; exit 99; fi"
        );
        let (if_cond, run_cmd, continue_on_error) = match st.behavior {
            StepBehavior::PassWriteMarker => (
                None,
                format!("{secret_probe}; printf 'ok-{idx}:scrubbed\\n' > {marker}"),
                false,
            ),
            StepBehavior::Fail { continue_on_error } => (
                None,
                format!("{secret_probe}; printf 'fail-{idx}:scrubbed\\n' > {marker}; exit 7"),
                continue_on_error,
            ),
            StepBehavior::AlwaysPassWriteMarker => (
                Some("${{ always() }}".to_string()),
                format!("{secret_probe}; printf 'ok-{idx}:scrubbed\\n' > {marker}"),
                false,
            ),
            StepBehavior::OnFailureWriteMarker => (
                Some("${{ failure() }}".to_string()),
                format!("{secret_probe}; printf 'ok-{idx}:scrubbed\\n' > {marker}"),
                false,
            ),
        };
        job_steps.push(StepSpec {
            id: Some(format!("s{idx}")),
            name: Some(format!("step-{idx}")),
            if_cond,
            run: Some(run_cmd),
            uses: None,
            env: BTreeMap::new(),
            continue_on_error,
        });
    }

    let mut jobs = BTreeMap::new();
    jobs.insert(
        "build".to_string(),
        JobSpec {
            runs_on: "ubuntu-latest".to_string(),
            needs: Vec::new(),
            if_cond: None,
            env: BTreeMap::new(),
            steps: job_steps,
        },
    );

    WorkflowSpec {
        name: "mbt-ci".to_string(),
        env: BTreeMap::new(),
        jobs,
    }
}

fn arb_workflow_with_failure() -> impl Strategy<Value = (Vec<GeneratedStep>, usize)> {
    // 3..=5 steps: step 0 always passes (so resume_from_step = k >= 1 has a valid prior snapshot),
    // one failing step at k in 1..len, and arbitrary behaviors for remaining steps.
    (3usize..=5).prop_flat_map(|len| {
        (Just(len), 1usize..len, prop::collection::vec(0u8..4, len)).prop_map(
            |(len, fail_idx, kinds)| {
                let mut steps = Vec::with_capacity(len);
                for (i, kind) in kinds.into_iter().enumerate() {
                    let behavior = if i == 0 {
                        StepBehavior::PassWriteMarker
                    } else if i == fail_idx {
                        StepBehavior::Fail {
                            continue_on_error: false,
                        }
                    } else {
                        match kind {
                            0 | 1 => StepBehavior::PassWriteMarker,
                            2 => StepBehavior::AlwaysPassWriteMarker,
                            _ => StepBehavior::OnFailureWriteMarker,
                        }
                    };
                    steps.push(GeneratedStep { behavior });
                }
                (steps, fail_idx)
            },
        )
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    #[test]
    fn mbt_workflow_executor_cow_snapshots_secret_scrubbing_and_mid_job_resume(
        (mut steps, fail_idx) in arb_workflow_with_failure()
    ) {
        ensure_host_secret_env_present();

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        rt.block_on(async move {
            let tmp = TempDir::new().expect("tempdir");
            let workspace = tmp.path().join("workspace");
            let snapshots = tmp.path().join("snapshots");
            fs::create_dir_all(&workspace).unwrap();
            fs::write(workspace.join("seed.txt"), "initial-seed\n").unwrap();

            let signer = ReceiptSigner::from_seed_bytes([42u8; 32]);
            let commit_sha = "0123456789abcdef0123456789abcdef01234567";

            let mut oracle = ExecutorStateOracle::default();
            oracle
                .workspace_files
                .insert("seed.txt".to_string(), "initial-seed\n".to_string());

            // ---------------------------------------------------------------
            // Phase 1: Initial run with failing step at `fail_idx`
            // ---------------------------------------------------------------
            let spec1 = build_workflow_spec(&steps);
            let expected_passed1 = oracle.simulate_run(&steps, 0);
            assert!(!expected_passed1, "workflow with hard failure must fail");

            let report1 = execute_workflow_job(
                &spec1,
                "build",
                &workspace,
                &snapshots,
                commit_sha,
                None,
                Some(&signer),
            )
            .await
            .expect("execute initial workflow");

            assert_eq!(report1.passed, expected_passed1);
            assert_eq!(report1.resumed_from_step, None);
            assert_eq!(report1.steps.len(), oracle.expected_results.len());

            // Verify SLSA provenance DSSE envelope is minted ONLY when the job passes
            if report1.passed {
                let dsse1 = report1
                    .slsa_provenance_dsse
                    .as_ref()
                    .expect("SLSA provenance envelope on passing job");
                assert!(
                    verify_slsa_provenance(dsse1, &signer.public_key_hex())
                        .expect("verify SLSA provenance run 1")
                );
            } else {
                assert!(
                    report1.slsa_provenance_dsse.is_none(),
                    "failed job must never mint signed SLSA provenance"
                );
            }

            for (actual, expected) in report1.steps.iter().zip(oracle.expected_results.iter()) {
                assert_eq!(actual.step_index, expected.step_index);
                assert_eq!(actual.outcome, expected.outcome);
                assert_eq!(actual.exit_code, expected.exit_code);

                match &expected.snapshot_files {
                    Some(expected_files) => {
                        let snap_dir = actual.snapshot_dir.as_ref().expect("snapshot_dir present");
                        let snap_path = std::path::Path::new(snap_dir);
                        assert!(snap_path.is_dir(), "snapshot dir must exist");
                        for (fname, fcontent) in expected_files {
                            let content = fs::read_to_string(snap_path.join(fname))
                                .expect("read snapshot file");
                            assert_eq!(&content, fcontent);
                            assert!(
                                !content.contains(HOST_SECRET_ENV_VAL),
                                "host secret must never leak into step outputs"
                            );
                        }
                    }
                    None => {
                        assert!(actual.snapshot_dir.is_none());
                    }
                }
            }

            // ---------------------------------------------------------------
            // Phase 2: Invalid resume step bounds & missing snapshot checks
            // ---------------------------------------------------------------
            let oob_err = execute_workflow_job(
                &spec1,
                "build",
                &workspace,
                &snapshots,
                commit_sha,
                Some(steps.len()),
                None,
            )
            .await
            .expect_err("out-of-bounds resume step must error");
            assert!(matches!(oob_err, RunnerError::InvalidResumeStep { .. }));

            // ---------------------------------------------------------------
            // Phase 3: Tamper with workspace, fix step `fail_idx`, and resume from `fail_idx`!
            // ---------------------------------------------------------------
            fs::write(workspace.join("stray_dirty.txt"), "must-be-rolled-back\n").unwrap();
            fs::write(workspace.join("seed.txt"), "corrupted-before-resume\n").unwrap();

            steps[fail_idx].behavior = StepBehavior::PassWriteMarker;
            let spec2 = build_workflow_spec(&steps);
            let expected_passed2 = oracle.simulate_run(&steps, fail_idx);
            assert!(expected_passed2, "resumed workflow with fixed step must pass");

            let report2 = execute_workflow_job(
                &spec2,
                "build",
                &workspace,
                &snapshots,
                commit_sha,
                Some(fail_idx),
                Some(&signer),
            )
            .await
            .expect("execute resumed workflow");

            assert_eq!(report2.passed, expected_passed2);
            assert_eq!(report2.resumed_from_step, Some(fail_idx));
            assert_eq!(report2.steps.len(), oracle.expected_results.len());

            // Stray dirty file MUST have been wiped when restoring snapshot `step-(fail_idx - 1)`!
            assert!(
                !workspace.join("stray_dirty.txt").exists(),
                "mid-job resume must restore clean CoW snapshot without stray files"
            );
            assert_eq!(
                fs::read_to_string(workspace.join("seed.txt")).unwrap(),
                "initial-seed\n"
            );

            for (actual, expected) in report2.steps.iter().zip(oracle.expected_results.iter()) {
                assert_eq!(actual.step_index, expected.step_index);
                assert_eq!(actual.outcome, expected.outcome);
                assert_eq!(actual.exit_code, expected.exit_code);
                if let Some(expected_files) = &expected.snapshot_files {
                    let snap_dir = actual.snapshot_dir.as_ref().expect("snapshot_dir present");
                    let snap_path = std::path::Path::new(snap_dir);
                    for (fname, fcontent) in expected_files {
                        let content = fs::read_to_string(snap_path.join(fname))
                            .expect("read resumed snapshot file");
                        assert_eq!(&content, fcontent);
                    }
                    assert!(!snap_path.join("stray_dirty.txt").exists());
                }
            }

            let dsse2 = report2
                .slsa_provenance_dsse
                .as_ref()
                .expect("SLSA provenance envelope on resume");
            assert!(
                verify_slsa_provenance(dsse2, &signer.public_key_hex())
                    .expect("verify SLSA provenance run 2")
            );
        });
    }
}
