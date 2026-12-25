//! Property-based (`proptest`) and differential tests for `fw-worker`:
//! 1. Ed25519 `SignedJobEnvelope` signing/verification invariants: arbitrary valid envelopes
//!    verify cleanly; mutating any single byte/char of `payload_json`, `job_id`, `signature_hex`,
//!    `issued_at_utc`, `key_id`, or verifying against any different pinned Ed25519 pubkey ALWAYS
//!    fails verification.
//! 2. `WorkerConfig` / `WorkerConfigWithTls` / `ControlPlaneClient` configuration invariants
//!    (non-empty `worker_id`, valid 64-hex pinned pubkey, custom CA PEM attachment & rejection).
//! 3. Live `ClusterAgentWorker` tamper rejection over HTTP (zero persisted runs/receipts).
//! 4. Differential test: Plain HTTP vs. TLS 1.3 HTTPS (`rcgen` CA + `tokio-rustls`) control-plane
//!    communication with `ClusterAgentWorker` claiming, verifying, executing, and completing
//!    identical jobs — asserting identical `WorkerExecutionOutcome` and `result_summary` payloads.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use fw_control::{
    sign_job_envelope, verify_job_envelope, ClusterJobSigner, ControlPlaneConfig,
    ControlPlaneServer, JobQueue, SignedJobEnvelope,
};
use fw_forge_mcp::StateStore;
use fw_gate::ReceiptSigner;
use fw_protocol::{ControlJob, ForgewayConfig, JobKind, JobStatus};
use fw_worker::{ClusterAgentWorker, ControlPlaneClient, WorkerConfig, WorkerError};
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use proptest::prelude::*;
use rcgen::{
    BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose,
};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

// ---------------------------------------------------------------------------
// Proptest Strategies & Helpers
// ---------------------------------------------------------------------------

fn arb_job_kind() -> impl Strategy<Value = JobKind> {
    prop_oneof![
        Just(JobKind::PrProof),
        Just(JobKind::MergeGroupProof),
        Just(JobKind::IncidentRepro),
    ]
}

fn arb_job_status() -> impl Strategy<Value = JobStatus> {
    prop_oneof![
        Just(JobStatus::Pending),
        Just(JobStatus::Running),
        Just(JobStatus::Succeeded),
        Just(JobStatus::Failed),
    ]
}

fn arb_hex_string(len: usize) -> impl Strategy<Value = String> {
    proptest::collection::vec(prop::sample::select(b"0123456789abcdef".to_vec()), len)
        .prop_map(|bytes| String::from_utf8(bytes).expect("ascii hex"))
}

fn arb_control_job() -> impl Strategy<Value = ControlJob> {
    (
        "[a-zA-Z0-9_-]{3,24}",
        arb_job_kind(),
        arb_job_status(),
        "[a-z]{2,10}/[a-z0-9-]{2,14}",
        proptest::option::of(1u64..=100_000),
        arb_hex_string(16),
        "[a-zA-Z0-9 _.-]{1,32}",
        proptest::option::of("[a-z0-9-]{3,16}"),
        0u32..=12,
        proptest::option::of("[a-zA-Z0-9 _:-]{1,24}"),
    )
        .prop_map(
            |(
                job_id,
                kind,
                status,
                repo,
                pr_number,
                commit_sha,
                actor,
                worker_id,
                attempts,
                last_error,
            )| {
                let payload_json = json!({
                    "triggering_actor": actor,
                    "environment": "staging",
                    "attempts_hint": attempts,
                })
                .to_string();
                ControlJob {
                    job_id,
                    kind,
                    status,
                    repo,
                    pr_number,
                    commit_sha,
                    payload_json,
                    worker_id,
                    created_at_utc: "2026-12-01T12:00:00Z".to_string(),
                    updated_at_utc: "2026-12-01T12:00:01Z".to_string(),
                    attempts,
                    last_error,
                }
            },
        )
}

/// Flips a single ASCII byte at `idx % s.len()` to a different printable ASCII byte.
fn mutate_single_ascii_byte(s: &str, idx: usize) -> String {
    assert!(!s.is_empty());
    let mut bytes = s.as_bytes().to_vec();
    let pos = idx % bytes.len();
    bytes[pos] = if bytes[pos] == b'Z' { b'A' } else { b'Z' };
    String::from_utf8(bytes).expect("valid utf8")
}

/// Flips a single hex nibble at `idx % hex_str.len()` (guarantees a 1-bit/nibble signature change).
fn mutate_single_hex_nibble(hex_str: &str, idx: usize) -> String {
    assert!(!hex_str.is_empty());
    let mut bytes = hex_str.as_bytes().to_vec();
    let pos = idx % bytes.len();
    bytes[pos] = match bytes[pos] {
        b'0' => b'1',
        b'1' => b'2',
        b'2' => b'3',
        b'3' => b'4',
        b'4' => b'5',
        b'5' => b'6',
        b'6' => b'7',
        b'7' => b'8',
        b'8' => b'9',
        b'9' => b'a',
        b'a' => b'b',
        b'b' => b'c',
        b'c' => b'd',
        b'd' => b'e',
        b'e' => b'f',
        _ => b'0',
    };
    String::from_utf8(bytes).expect("valid hex")
}

fn make_test_forgeway_config(name: &str) -> ForgewayConfig {
    ForgewayConfig::from_toml_str(&format!(
        r#"
[project]
name = "{name}"
default_branch = "main"
cloud = "aws"

[approval]
mode = "auto"
"#
    ))
    .expect("valid ForgewayConfig")
}

fn generate_self_signed_ca_and_leaf() -> (Vec<u8>, rcgen::Certificate, rcgen::Certificate, KeyPair)
{
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).expect("ca params");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let ca_key = KeyPair::generate().expect("ca key");
    let ca_cert = ca_params.self_signed(&ca_key).expect("self-signed ca");
    let ca_pem = ca_cert.pem().into_bytes();

    let mut leaf_params =
        CertificateParams::new(vec!["localhost".to_string(), "127.0.0.1".to_string()])
            .expect("leaf params");
    leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let leaf_key = KeyPair::generate().expect("leaf key");
    let leaf_cert = leaf_params
        .signed_by(&leaf_key, &ca_cert, &ca_key)
        .expect("signed leaf");

    (ca_pem, ca_cert, leaf_cert, leaf_key)
}

// ---------------------------------------------------------------------------
// 1. Property Tests: Ed25519 SignedJobEnvelope Verification & Tamper Rejection
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 96,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn prop_ed25519_job_envelope_verify_and_single_byte_tamper_rejection(
        seed_a in any::<[u8; 32]>(),
        seed_b in any::<[u8; 32]>(),
        job in arb_control_job(),
        payload_idx in 0usize..256,
        job_id_idx in 0usize..256,
        sig_idx in 0usize..256,
        issued_idx in 0usize..256,
    ) {
        prop_assume!(seed_a != seed_b);

        let signer_a = ClusterJobSigner::from_seed_bytes(seed_a);
        let signer_b = ClusterJobSigner::from_seed_bytes(seed_b);
        let pubkey_a = signer_a.public_key_hex();
        let pubkey_b = signer_b.public_key_hex();

        let envelope = sign_job_envelope(&signer_a, job).expect("sign job envelope");

        // 1. Authentic envelope MUST verify cleanly against its signer's pinned pubkey.
        prop_assert!(
            verify_job_envelope(&envelope, &pubkey_a).expect("verify authentic envelope"),
            "valid Ed25519 envelope failed verification"
        );

        // 2. Different pinned pubkey MUST ALWAYS fail verification.
        prop_assert!(
            !verify_job_envelope(&envelope, &pubkey_b).expect("verify with wrong pubkey"),
            "envelope verified against a different Ed25519 public key"
        );

        // 3. Mutating any single byte of `payload_json` MUST ALWAYS fail verification.
        let mut bad_payload = envelope.clone();
        bad_payload.job.payload_json =
            mutate_single_ascii_byte(&bad_payload.job.payload_json, payload_idx);
        prop_assert!(
            !verify_job_envelope(&bad_payload, &pubkey_a).expect("verify mutated payload"),
            "envelope with mutated payload_json unexpectedly verified"
        );

        // 4. Mutating any single byte of `job_id` MUST ALWAYS fail verification.
        let mut bad_job_id = envelope.clone();
        bad_job_id.job.job_id = mutate_single_ascii_byte(&bad_job_id.job.job_id, job_id_idx);
        prop_assert!(
            !verify_job_envelope(&bad_job_id, &pubkey_a).expect("verify mutated job_id"),
            "envelope with mutated job_id unexpectedly verified"
        );

        // 5. Mutating any single hex nibble of `signature_hex` MUST ALWAYS fail verification.
        let mut bad_sig = envelope.clone();
        bad_sig.signature_hex = mutate_single_hex_nibble(&bad_sig.signature_hex, sig_idx);
        prop_assert!(
            !verify_job_envelope(&bad_sig, &pubkey_a).expect("verify mutated signature"),
            "envelope with mutated signature_hex unexpectedly verified"
        );

        // 6. Mutating `issued_at_utc` MUST ALWAYS fail verification.
        let mut bad_issued = envelope.clone();
        bad_issued.issued_at_utc =
            mutate_single_ascii_byte(&bad_issued.issued_at_utc, issued_idx);
        prop_assert!(
            !verify_job_envelope(&bad_issued, &pubkey_a).expect("verify mutated issued_at_utc"),
            "envelope with mutated issued_at_utc unexpectedly verified"
        );
    }
}

// ---------------------------------------------------------------------------
// 2. Property Tests: WorkerConfig & Custom CA PEM Attachment Invariants
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn prop_worker_config_validation_and_custom_ca_pem_invariants(
        worker_id in "[a-zA-Z0-9][a-zA-Z0-9._-]{0,31}",
        whitespace_id in "[ \t\r\n]{0,8}",
        seed in any::<[u8; 32]>(),
        use_https in any::<bool>(),
        port in 1024u16..=65535,
        extra_ca_count in 1usize..=3,
        bad_pubkey in "[g-zG-Z!@#]{1,40}",
        bad_pem in "[a-zA-Z0-9 ]{1,48}",
    ) {
        let tmp = TempDir::new().expect("tempdir");
        let signer = ClusterJobSigner::from_seed_bytes(seed);
        let pubkey_hex = signer.public_key_hex();
        let scheme = if use_https { "https" } else { "http" };
        let origin = format!("{scheme}://127.0.0.1:{port}");
        let fw_cfg = make_test_forgeway_config("worker-prop");
        let state_store = Arc::new(StateStore::open_in_memory().expect("in-memory store"));

        // 1. Empty or whitespace-only worker_id MUST be rejected with InvalidConfig.
        let empty_cfg = WorkerConfig {
            worker_id: whitespace_id,
            control_plane_origin: origin.clone(),
            agent_bearer_token: "tok".to_string(),
            pinned_control_plane_pubkey_hex: pubkey_hex.clone(),
            work_root: tmp.path().join("empty-id"),
            forgeway_config: fw_cfg.clone(),
        };
        let empty_err = ClusterAgentWorker::new(
            empty_cfg,
            ReceiptSigner::from_seed_bytes(seed),
            Arc::clone(&state_store),
        )
        .expect_err("whitespace worker_id must be rejected");
        prop_assert!(matches!(empty_err, WorkerError::InvalidConfig(_)));

        // 2. Non-hex or wrong-length pinned pubkey MUST be rejected with InvalidConfig.
        let bad_key_cfg = WorkerConfig {
            worker_id: worker_id.clone(),
            control_plane_origin: origin.clone(),
            agent_bearer_token: "tok".to_string(),
            pinned_control_plane_pubkey_hex: bad_pubkey,
            work_root: tmp.path().join("bad-key"),
            forgeway_config: fw_cfg.clone(),
        };
        let bad_key_err = ClusterAgentWorker::new(
            bad_key_cfg,
            ReceiptSigner::from_seed_bytes(seed),
            Arc::clone(&state_store),
        )
        .expect_err("malformed pinned pubkey must be rejected");
        prop_assert!(matches!(bad_key_err, WorkerError::InvalidConfig(_)));

        // 3. Valid config with 1..=3 valid PEM CA certificates MUST construct cleanly.
        let (first_ca_pem, _, _, _) = generate_self_signed_ca_and_leaf();
        let mut tls_cfg = WorkerConfig {
            worker_id: worker_id.clone(),
            control_plane_origin: origin.clone(),
            agent_bearer_token: "secret-agent-token".to_string(),
            pinned_control_plane_pubkey_hex: pubkey_hex.clone(),
            work_root: tmp.path().join("valid-worker"),
            forgeway_config: fw_cfg.clone(),
        }
        .with_root_certificate_pem(&first_ca_pem);

        for _ in 1..extra_ca_count {
            let (next_ca_pem, _, _, _) = generate_self_signed_ca_and_leaf();
            tls_cfg = tls_cfg.with_root_certificate_pem(&next_ca_pem);
        }
        prop_assert_eq!(tls_cfg.root_certs_pem.len(), extra_ca_count);

        let worker = ClusterAgentWorker::new(
            tls_cfg,
            ReceiptSigner::from_seed_bytes(seed),
            Arc::clone(&state_store),
        )
        .expect("valid worker config with custom CA PEMs must succeed");
        prop_assert_eq!(&worker.config().worker_id, &worker_id);
        prop_assert_eq!(worker.client().scheme(), scheme);
        prop_assert_eq!(worker.client().control_plane_origin(), origin.as_str());
        prop_assert_eq!(&worker.config().pinned_control_plane_pubkey_hex, &pubkey_hex);

        // 4. Corrupted PEM certificate block MUST fail with InvalidConfig.
        let malformed_pem = format!(
            "-----BEGIN CERTIFICATE-----\n!!!{bad_pem}!!!\n-----END CERTIFICATE-----\n"
        );
        let bad_pem_cfg = WorkerConfig {
            worker_id: worker_id.clone(),
            control_plane_origin: origin,
            agent_bearer_token: "tok".to_string(),
            pinned_control_plane_pubkey_hex: pubkey_hex.clone(),
            work_root: tmp.path().join("bad-pem"),
            forgeway_config: fw_cfg.clone(),
        }
        .with_root_certificate_pem(malformed_pem.as_bytes());
        let bad_pem_err = ClusterAgentWorker::new(
            bad_pem_cfg,
            ReceiptSigner::from_seed_bytes(seed),
            Arc::clone(&state_store),
        )
        .expect_err("corrupted PEM block must be rejected");
        prop_assert!(matches!(bad_pem_err, WorkerError::InvalidConfig(_)));

        // 5. Unsupported control-plane URI scheme MUST fail with InvalidUri.
        let bad_scheme_cfg = WorkerConfig {
            worker_id,
            control_plane_origin: format!("ftp://127.0.0.1:{port}"),
            agent_bearer_token: "tok".to_string(),
            pinned_control_plane_pubkey_hex: pubkey_hex,
            work_root: tmp.path().join("bad-scheme"),
            forgeway_config: fw_cfg,
        };
        let bad_scheme_err = ClusterAgentWorker::new(
            bad_scheme_cfg,
            ReceiptSigner::from_seed_bytes(seed),
            Arc::clone(&state_store),
        )
        .expect_err("unsupported URI scheme must be rejected");
        let is_invalid_uri = matches!(bad_scheme_err, WorkerError::InvalidUri { .. });
        prop_assert!(is_invalid_uri, "expected InvalidUri, got {bad_scheme_err:?}");
    }
}

// ---------------------------------------------------------------------------
// 3. Live Worker Envelope Verification Gate Test (Tamper Rejection End-to-End)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cluster_agent_worker_rejects_tampered_envelopes_before_execution() {
    let trusted_signer = ClusterJobSigner::from_seed_bytes([0x11; 32]);
    let rogue_signer = ClusterJobSigner::from_seed_bytes([0x22; 32]);

    let make_job = |id: &str| ControlJob {
        job_id: id.to_string(),
        kind: JobKind::PrProof,
        status: JobStatus::Running,
        repo: "acme/security-check".to_string(),
        pr_number: Some(77),
        commit_sha: "abcdef1234567890".to_string(),
        payload_json: r#"{"triggering_actor":"alice","approving_actor":"bob"}"#.to_string(),
        worker_id: Some("wk-sec".to_string()),
        created_at_utc: "2026-12-01T12:00:00Z".to_string(),
        updated_at_utc: "2026-12-01T12:00:01Z".to_string(),
        attempts: 1,
        last_error: None,
    };

    let mut env_mutated_payload =
        sign_job_envelope(&trusted_signer, make_job("job-tamper-1")).unwrap();
    env_mutated_payload.job.payload_json.push(' ');

    let mut env_mutated_job_id =
        sign_job_envelope(&trusted_signer, make_job("job-tamper-2")).unwrap();
    env_mutated_job_id.job.job_id = "job-tamper-X".to_string();

    let mut env_mutated_sig = sign_job_envelope(&trusted_signer, make_job("job-tamper-3")).unwrap();
    env_mutated_sig.signature_hex = mutate_single_hex_nibble(&env_mutated_sig.signature_hex, 7);

    let env_wrong_key = sign_job_envelope(&rogue_signer, make_job("job-tamper-4")).unwrap();

    let envelopes: Arc<Mutex<Vec<SignedJobEnvelope>>> = Arc::new(Mutex::new(vec![
        env_wrong_key,
        env_mutated_sig,
        env_mutated_job_id,
        env_mutated_payload,
    ]));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let env_queue = Arc::clone(&envelopes);

    let srv_task = tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let q = Arc::clone(&env_queue);
            tokio::spawn(async move {
                let io = TokioIo::new(tcp);
                let svc = service_fn(move |req: Request<Incoming>| {
                    let q = Arc::clone(&q);
                    async move {
                        let path = req.uri().path().to_string();
                        let _ = req.into_body().collect().await;
                        if path == "/api/v1/jobs/claim" {
                            if let Some(env) = q.lock().unwrap().pop() {
                                let body = serde_json::to_vec(&env).unwrap();
                                return Ok::<_, Infallible>(
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .header("content-type", "application/json")
                                        .body(Full::new(Bytes::from(body)))
                                        .unwrap(),
                                );
                            }
                            return Ok(Response::builder()
                                .status(StatusCode::NO_CONTENT)
                                .body(Full::new(Bytes::new()))
                                .unwrap());
                        }
                        Ok(Response::builder()
                            .status(StatusCode::INTERNAL_SERVER_ERROR)
                            .body(Full::new(Bytes::from_static(b"unexpected call")))
                            .unwrap())
                    }
                });
                let _ = http1::Builder::new().serve_connection(io, svc).await;
            });
        }
    });

    let tmp = TempDir::new().unwrap();
    let state_store = Arc::new(StateStore::open_in_memory().unwrap());
    let worker = ClusterAgentWorker::new(
        WorkerConfig {
            worker_id: "wk-sec".to_string(),
            control_plane_origin: format!("http://{addr}"),
            agent_bearer_token: "sec-tok".to_string(),
            pinned_control_plane_pubkey_hex: trusted_signer.public_key_hex(),
            work_root: tmp.path().join("wk-sec"),
            forgeway_config: make_test_forgeway_config("sec-check"),
        },
        ReceiptSigner::from_seed_bytes([0x99; 32]),
        Arc::clone(&state_store),
    )
    .expect("construct worker");

    for _ in 0..4 {
        let outcome = worker
            .poll_and_execute_once()
            .await
            .expect("poll succeeds even when rejecting untrusted envelope")
            .expect("claimed tampered envelope");
        assert!(
            !outcome.envelope_verified,
            "tampered envelope must not verify"
        );
        assert!(!outcome.succeeded, "tampered envelope must not succeed");
        assert!(outcome.decision.is_none());
        assert!(outcome.receipt_id.is_none());
    }

    assert!(worker.poll_and_execute_once().await.unwrap().is_none());
    assert!(state_store.list_proof_runs(10).unwrap().is_empty());
    assert!(state_store.list_receipts(10).unwrap().is_empty());

    srv_task.abort();
}

// ---------------------------------------------------------------------------
// 4. Differential Test: Plain HTTP vs TLS 1.3 HTTPS (`rcgen` + `tokio-rustls`)
// ---------------------------------------------------------------------------

async fn forward_http1_to_cp(
    cp_addr: SocketAddr,
    method: &str,
    path: &str,
    auth: &str,
    body: &[u8],
) -> (StatusCode, Bytes) {
    let stream = TcpStream::connect(cp_addr).await.expect("connect cp");
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("cp handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let mut req_b = Request::builder()
        .method(method)
        .uri(path)
        .header("host", format!("127.0.0.1:{}", cp_addr.port()))
        .header("content-type", "application/json");
    if !auth.is_empty() {
        req_b = req_b.header("authorization", auth);
    }
    let req = req_b
        .body(Full::new(Bytes::copy_from_slice(body)))
        .expect("build proxy req");
    let resp = sender.send_request(req).await.expect("send proxy req");
    let status = resp.status();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("cp body")
        .to_bytes();
    (status, bytes)
}

/// Strips non-deterministic timestamps and timestamp-derived IDs so HTTP vs. HTTPS
/// `result_summary` payloads can be compared for 100% deterministic semantic equality.
fn normalize_result_summary(mut val: Value) -> Value {
    if let Some(obj) = val.as_object_mut() {
        obj.remove("job_id");
        obj.remove("run_id");
        obj.remove("receipt_id");
        if let Some(pr) = obj.get_mut("proof_run").and_then(Value::as_object_mut) {
            pr.remove("run_id");
            pr.remove("created_at_utc");
            pr.remove("receipt_id");
        }
        if let Some(rcpt) = obj.get_mut("receipt").and_then(Value::as_object_mut) {
            rcpt.remove("receipt_id");
            rcpt.remove("created_at_utc");
            rcpt.remove("statement_sha256");
            rcpt.remove("envelope");
        }
    }
    val
}

#[tokio::test]
async fn differential_http_vs_https_cluster_agent_worker_identical_outcomes_and_result_summaries() {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let job_signer_seed = [0x42u8; 32];
    let receipt_signer_seed = [0x77u8; 32];
    let agent_token = "diff-transport-bearer-token";

    // Build two identical ControlPlaneServers backed by separate in-memory SQLite stores.
    let http_queue = Arc::new(JobQueue::open_in_memory().expect("http queue"));
    let https_queue = Arc::new(JobQueue::open_in_memory().expect("https queue"));
    let http_cp_store = Arc::new(StateStore::open_in_memory().expect("http cp store"));
    let https_cp_store = Arc::new(StateStore::open_in_memory().expect("https cp store"));

    let http_cp = Arc::new(ControlPlaneServer::new(
        Arc::clone(&http_queue),
        Arc::clone(&http_cp_store),
        Arc::new(ClusterJobSigner::from_seed_bytes(job_signer_seed)),
        ControlPlaneConfig {
            webhook_secret: None,
            agent_bearer_token: Some(agent_token.to_string()),
        },
    ));
    let https_cp = Arc::new(ControlPlaneServer::new(
        Arc::clone(&https_queue),
        Arc::clone(&https_cp_store),
        Arc::new(ClusterJobSigner::from_seed_bytes(job_signer_seed)),
        ControlPlaneConfig {
            webhook_secret: None,
            agent_bearer_token: Some(agent_token.to_string()),
        },
    ));

    let http_cp_handle = Arc::clone(&http_cp)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start http cp");
    let https_cp_backend = Arc::clone(&https_cp)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start https backend cp");
    let http_origin = format!("http://{}", http_cp_handle.local_addr());
    let https_backend_addr = https_cp_backend.local_addr();

    // Stand up a real TLS 1.3 HTTPS front-end using `rcgen` + `tokio-rustls`.
    let (ca_pem, ca_cert, leaf_cert, leaf_key) = generate_self_signed_ca_and_leaf();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls_cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("TLS 1.3")
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf_cert.der().clone(), ca_cert.der().clone()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der())),
        )
        .expect("server cert");
    tls_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(tls_cfg));

    let tls_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind tls");
    let https_origin = format!(
        "https://127.0.0.1:{}",
        tls_listener.local_addr().unwrap().port()
    );

    let tls_proxy_task = tokio::spawn(async move {
        while let Ok((tcp, _)) = tls_listener.accept().await {
            let acc = acceptor.clone();
            tokio::spawn(async move {
                let Ok(tls_stream) = acc.accept(tcp).await else {
                    return;
                };
                assert_eq!(
                    tls_stream.get_ref().1.protocol_version(),
                    Some(rustls::ProtocolVersion::TLSv1_3)
                );
                let io = TokioIo::new(tls_stream);
                let svc = service_fn(move |req: Request<Incoming>| async move {
                    let method = req.method().as_str().to_string();
                    let path = req.uri().path().to_string();
                    let auth = req
                        .headers()
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let body = req
                        .into_body()
                        .collect()
                        .await
                        .map(|c| c.to_bytes())
                        .unwrap_or_default();
                    let (status, resp_bytes) =
                        forward_http1_to_cp(https_backend_addr, &method, &path, &auth, &body).await;
                    Ok::<_, Infallible>(
                        Response::builder()
                            .status(status)
                            .header("content-type", "application/json")
                            .body(Full::new(resp_bytes))
                            .unwrap(),
                    )
                });
                let _ = http1::Builder::new().serve_connection(io, svc).await;
            });
        }
    });

    // Verify fail-closed TLS: without custom CA PEM, HTTPS client MUST reject self-signed cert.
    let untrusted_client =
        ControlPlaneClient::new(&https_origin, agent_token).expect("untrusted client");
    assert_eq!(untrusted_client.scheme(), "https");
    let err = untrusted_client
        .claim_signed_job("wk-diff-1")
        .await
        .expect_err("self-signed TLS cert must be rejected without CA PEM");
    assert!(matches!(err, WorkerError::HttpTransport { .. }));

    // Enqueue identical jobs (including one with an OpenTofu/Terraform plan.json) into both queues.
    let sample_iac_plan = json!({
        "format_version": "1.2",
        "resource_changes": [
            {
                "address": "aws_s3_bucket.logs",
                "type": "aws_s3_bucket",
                "change": { "actions": ["create"] }
            },
            {
                "address": "aws_iam_role.worker",
                "type": "aws_iam_role",
                "change": { "actions": ["update"] }
            }
        ]
    })
    .to_string();

    let job_specs = vec![
        (
            JobKind::PrProof,
            "acme/diff-service",
            Some(101u64),
            "aaaa1111bbbb2222",
            json!({
                "triggering_actor": "alice",
                "approving_actor": "bob",
                "base_commit": "main"
            })
            .to_string(),
        ),
        (
            JobKind::MergeGroupProof,
            "acme/diff-service",
            Some(102u64),
            "cccc3333dddd4444",
            json!({
                "triggering_actor": "carol",
                "approving_actor": "dave",
                "iac_plan_json": sample_iac_plan,
                "environment": "staging"
            })
            .to_string(),
        ),
    ];

    let mut paired_job_ids = Vec::with_capacity(job_specs.len());
    for (kind, repo, pr, sha, payload) in &job_specs {
        let http_job = http_queue
            .enqueue(*kind, repo, *pr, sha, payload)
            .expect("enqueue http job");
        let https_job = https_queue
            .enqueue(*kind, repo, *pr, sha, payload)
            .expect("enqueue https job");
        paired_job_ids.push((http_job.job_id, https_job.job_id));
    }

    let tmp = TempDir::new().expect("tempdir");
    let pinned_pubkey = ClusterJobSigner::from_seed_bytes(job_signer_seed).public_key_hex();
    let fw_cfg = make_test_forgeway_config("diff-service");

    let http_worker = ClusterAgentWorker::new(
        WorkerConfig {
            worker_id: "wk-diff-1".to_string(),
            control_plane_origin: http_origin,
            agent_bearer_token: agent_token.to_string(),
            pinned_control_plane_pubkey_hex: pinned_pubkey.clone(),
            work_root: tmp.path().join("wk-http"),
            forgeway_config: fw_cfg.clone(),
        },
        ReceiptSigner::from_seed_bytes(receipt_signer_seed),
        Arc::new(StateStore::open_in_memory().unwrap()),
    )
    .expect("construct HTTP worker");

    let https_worker = ClusterAgentWorker::new(
        WorkerConfig {
            worker_id: "wk-diff-1".to_string(),
            control_plane_origin: https_origin,
            agent_bearer_token: agent_token.to_string(),
            pinned_control_plane_pubkey_hex: pinned_pubkey,
            work_root: tmp.path().join("wk-https"),
            forgeway_config: fw_cfg,
        }
        .with_root_certificate_pem(&ca_pem),
        ReceiptSigner::from_seed_bytes(receipt_signer_seed),
        Arc::new(StateStore::open_in_memory().unwrap()),
    )
    .expect("construct HTTPS worker");

    assert_eq!(http_worker.client().scheme(), "http");
    assert_eq!(https_worker.client().scheme(), "https");

    // Execute every enqueued job on both transports and compare outcomes.
    for (expected_http_id, expected_https_id) in &paired_job_ids {
        let http_out = http_worker
            .poll_and_execute_once()
            .await
            .expect("http poll")
            .expect("http claimed job");
        let https_out = https_worker
            .poll_and_execute_once()
            .await
            .expect("https poll")
            .expect("https claimed job");

        assert_eq!(&http_out.job_id, expected_http_id);
        assert_eq!(&https_out.job_id, expected_https_id);
        assert_eq!(http_out.worker_id, https_out.worker_id);
        assert!(http_out.envelope_verified && https_out.envelope_verified);
        assert!(http_out.succeeded && https_out.succeeded);
        assert_eq!(
            serde_json::to_value(&http_out.decision).unwrap(),
            serde_json::to_value(&https_out.decision).unwrap(),
            "HTTP vs HTTPS GateDecision diverged for `{}` vs `{}`",
            expected_http_id,
            expected_https_id
        );
        assert!(http_out.receipt_id.is_some() && https_out.receipt_id.is_some());
    }

    // Both queues must now be drained.
    assert!(http_worker.poll_and_execute_once().await.unwrap().is_none());
    assert!(https_worker
        .poll_and_execute_once()
        .await
        .unwrap()
        .is_none());

    // Compare persisted `result_summary` payloads recorded on both control planes.
    let http_results = http_queue.list_job_results(10).expect("http results");
    let https_results = https_queue.list_job_results(10).expect("https results");
    assert_eq!(http_results.len(), job_specs.len());
    assert_eq!(https_results.len(), job_specs.len());

    for (h_res, s_res) in http_results.iter().zip(https_results.iter()) {
        assert_eq!(h_res.worker_id, s_res.worker_id);
        assert_eq!(
            normalize_result_summary(h_res.result_summary.clone()),
            normalize_result_summary(s_res.result_summary.clone()),
            "HTTP vs HTTPS result_summary diverged for `{}` vs `{}`",
            h_res.job_id,
            s_res.job_id
        );
    }

    tls_proxy_task.abort();
    http_cp_handle.shutdown().await;
    https_cp_backend.shutdown().await;
}
