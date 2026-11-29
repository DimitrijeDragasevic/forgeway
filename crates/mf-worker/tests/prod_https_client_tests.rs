//! Production HTTPS (`rustls-tls`) integration tests for `mf_worker::ControlPlaneClient`
//! and `WorkerConfig::with_root_certificate_pem`:
//! - Spins up a real TLS 1.3 HTTPS control-plane endpoint using `rustls::ServerConnection` +
//!   `rustls::StreamOwned` with an RFC 5280 Root CA -> Server Leaf X.509 certificate chain.
//! - Proves `ControlPlaneClient` rejects untrusted TLS certificates by default (fail-closed TLS).
//! - Proves `ControlPlaneClient::with_root_certificate_pem` and
//!   `WorkerConfig::with_root_certificate_pem` establish authenticated TLS 1.3 sessions,
//!   verify Ed25519 `SignedJobEnvelope`s, sign DSSE receipts, and report job completion!

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use mf_control::{sign_job_envelope, ClusterJobSigner};
use mf_forge_mcp::StateStore;
use mf_gate::ReceiptSigner;
use mf_protocol::{now_utc_rfc3339, ControlJob, JobKind, JobStatus, MakefastConfig};
use mf_worker::{ClusterAgentWorker, ControlPlaneClient, WorkerConfig};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use tempfile::TempDir;

const TEST_ROOT_CA_PEM: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIIBhDCCASqgAwIBAgIUSJPETONMwPGXMGs+jPwynExxZPMwCgYIKoZIzj0EAwIw\n\
IDEeMBwGA1UEAwwVTWFrZWZhc3QgVGVzdCBSb290IENBMB4XDTI2MTEyOTE1Mzg1\n\
OVoXDTQ2MTEyNDE1Mzg1OVowIDEeMBwGA1UEAwwVTWFrZWZhc3QgVGVzdCBSb290\n\
IENBMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEEetmrm3hiM3nW0XN4p7Fyb82\n\
oabmfj5eJkJmIlraJ4jv16w8zk6RjUOwOZoG8tn8Jfs/z7DGwHYtYYAT5BWXCaNC\n\
MEAwDwYDVR0TAQH/BAUwAwEB/zAOBgNVHQ8BAf8EBAMCAQYwHQYDVR0OBBYEFI0R\n\
FoeumfG0pga6T5Wl/Iv5/tpMMAoGCCqGSM49BAMCA0gAMEUCIQDclPLkQZRsjKDf\n\
hXvuBLyDOrVfYhgKhaHnwXUntJrx9AIgMlG5FoK0dZNHhZO4V+bwjm/guNYL6Zel\n\
Pt+acIjSyoE=\n\
-----END CERTIFICATE-----\n";

const TEST_SERVER_CERT_DER_B64: &str = "\
MIIBhzCCAS2gAwIBAgIUSFZbsHmHH25MrDtnWRkXvHksQMIwCgYIKoZIzj0EAwIw\
IDEeMBwGA1UEAwwVTWFrZWZhc3QgVGVzdCBSb290IENBMB4XDTI2MTEyOTE1Mzg1\
OVoXDTQ2MTEyNDE1Mzg1OVowFDESMBAGA1UEAwwJbG9jYWxob3N0MFkwEwYHKoZI\
zj0CAQYIKoZIzj0DAQcDQgAEFTHMIt47CnIZmg9pcaaasXUcxYewaRkW4CEMt/NG\
X293mG1BBzNILr/Y/CmzHbrftyS1CSZfrxpY3Hp68yv3PqNRME8wDAYDVR0TAQH/\
BAIwADAOBgNVHQ8BAf8EBAMCB4AwEwYDVR0lBAwwCgYIKwYBBQUHAwEwGgYDVR0R\
BBMwEYIJbG9jYWxob3N0hwR/AAABMAoGCCqGSM49BAMCA0gAMEUCIDoN5hbppQYb\
QATVN/hOEqyoJTUSMGHd61tKmmzZqlKlAiEA0BaWpWEgGNkj1qeEc+lRY/7aRjUv\
agPcwn4DhAPk2EA=";

const TEST_SERVER_KEY_DER_B64: &str = "\
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgvxCAO/67o49rowGf\
h3poG2EYortXXs3Htuo8evtyGKShRANCAAQVMcwi3jsKchmaD2lxppqxdRzFh7Bp\
GRbgIQy380Zfb3eYbUEHM0guv9j8KbMdut+3JLUJJl+vGljcenrzK/c+";

fn decode_b64(input: &str) -> Vec<u8> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut lut = [255u8; 256];
    for (i, &c) in TABLE.iter().enumerate() {
        lut[c as usize] = i as u8;
    }
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
        .collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    for chunk in clean.chunks(4) {
        let b0 = lut[chunk[0] as usize];
        let b1 = lut[chunk[1] as usize];
        out.push((b0 << 2) | (b1 >> 4));
        if chunk.len() > 2 {
            let b2 = lut[chunk[2] as usize];
            out.push((b1 << 4) | (b2 >> 2));
            if chunk.len() > 3 {
                let b3 = lut[chunk[3] as usize];
                out.push((b2 << 6) | b3);
            }
        }
    }
    out
}

#[tokio::test]
async fn https_control_plane_client_and_worker_enforce_tls_verification_and_custom_ca_pem() {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let cert_der = CertificateDer::from(decode_b64(TEST_SERVER_CERT_DER_B64));
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(decode_b64(
        TEST_SERVER_KEY_DER_B64,
    )));

    let tls_cfg = Arc::new(
        ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], key_der)
            .expect("valid TLS 1.3 ServerConfig"),
    );

    let signer = ClusterJobSigner::from_seed_bytes([0x44; 32]);
    let job = ControlJob {
        job_id: "job-https-tls-1".to_string(),
        kind: JobKind::PrProof,
        status: JobStatus::Running,
        repo: "acme/https-vpc-service".to_string(),
        pr_number: Some(443),
        commit_sha: "feedface123456".to_string(),
        payload_json: r#"{"triggering_actor":"alice","approving_actor":"bob"}"#.to_string(),
        worker_id: Some("tls-worker-1".to_string()),
        created_at_utc: now_utc_rfc3339(),
        updated_at_utc: now_utc_rfc3339(),
        attempts: 1,
        last_error: None,
    };
    let signed_env_json = serde_json::to_string(&sign_job_envelope(&signer, job).unwrap()).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral TLS port");
    let addr = listener.local_addr().unwrap();
    let claim_count = Arc::new(AtomicUsize::new(0));
    let complete_count = Arc::new(AtomicUsize::new(0));
    let claims_srv = Arc::clone(&claim_count);
    let completes_srv = Arc::clone(&complete_count);

    std::thread::spawn(move || {
        for stream_res in listener.incoming() {
            let Ok(tcp_stream) = stream_res else { break };
            let tls_cfg = Arc::clone(&tls_cfg);
            let env_json = signed_env_json.clone();
            let claims_srv = Arc::clone(&claims_srv);
            let completes_srv = Arc::clone(&completes_srv);

            std::thread::spawn(move || {
                let Ok(conn) = ServerConnection::new(tls_cfg) else {
                    return;
                };
                let tls_stream = StreamOwned::new(conn, tcp_stream);
                let mut reader = BufReader::new(tls_stream);

                let mut req_line = String::new();
                if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                    return;
                }
                let path = req_line.split_whitespace().nth(1).unwrap_or("").to_string();

                let mut content_len = 0usize;
                let mut auth_ok = false;
                loop {
                    let mut hdr = String::new();
                    if reader.read_line(&mut hdr).unwrap_or(0) == 0 || hdr == "\r\n" {
                        break;
                    }
                    let lower = hdr.to_ascii_lowercase();
                    if let Some(rest) = lower.strip_prefix("content-length:") {
                        content_len = rest.trim().parse().unwrap_or(0);
                    }
                    if lower.starts_with("authorization:")
                        && hdr.contains("Bearer tls-secret-token")
                    {
                        auth_ok = true;
                    }
                }

                let mut body_buf = vec![0u8; content_len];
                if content_len > 0 && reader.read_exact(&mut body_buf).is_err() {
                    return;
                }

                let stream = reader.get_mut();
                let write_resp = |s: &mut StreamOwned<ServerConnection, std::net::TcpStream>,
                                  status: &str,
                                  body: &str| {
                    let msg = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                    let _ = s.write_all(msg.as_bytes());
                    s.conn.send_close_notify();
                    let _ = s.flush();
                };

                if !auth_ok {
                    write_resp(stream, "401 Unauthorized", r#"{"error":"unauthorized"}"#);
                    return;
                }

                match path.as_str() {
                    "/api/v1/jobs/claim" => {
                        let n = claims_srv.fetch_add(1, Ordering::SeqCst);
                        if n == 0 {
                            write_resp(stream, "200 OK", &env_json);
                        } else {
                            let _ = stream.write_all(
                                b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                            stream.conn.send_close_notify();
                            let _ = stream.flush();
                        }
                    }
                    "/api/v1/jobs/complete" => {
                        completes_srv.fetch_add(1, Ordering::SeqCst);
                        write_resp(
                            stream,
                            "200 OK",
                            r#"{"job_id":"job-https-tls-1","worker_id":"tls-worker-1","completed":true}"#,
                        );
                    }
                    _ => {
                        write_resp(stream, "404 Not Found", "{}");
                    }
                }
            });
        }
    });

    let https_origin = format!("https://127.0.0.1:{}", addr.port());

    // 1. Without custom CA PEM, `ControlPlaneClient` MUST fail TLS verification against private CA!
    let untrusted_client =
        ControlPlaneClient::new(&https_origin, "tls-secret-token").expect("client build");
    assert_eq!(untrusted_client.scheme(), "https");
    let tls_err = untrusted_client
        .claim_signed_job("tls-worker-1")
        .await
        .expect_err("untrusted TLS cert must fail verification");
    assert!(tls_err.to_string().contains("HTTP transport error"));

    // 2. With `.with_root_certificate_pem(TEST_ROOT_CA_PEM)` on `WorkerConfig`, `ClusterAgentWorker`
    //    succeeds over real TLS 1.3, verifies the Ed25519 envelope, signs DSSE, and completes the job!
    let tmp = TempDir::new().unwrap();
    let mf_cfg = MakefastConfig::from_toml_str(
        r#"
[project]
name = "https-vpc-service"
default_branch = "main"
cloud = "aws"

[approval]
mode = "auto"
"#,
    )
    .unwrap();

    let state_store = Arc::new(StateStore::open_in_memory().unwrap());
    let worker_cfg = WorkerConfig {
        worker_id: "tls-worker-1".to_string(),
        control_plane_origin: https_origin.clone(),
        agent_bearer_token: "tls-secret-token".to_string(),
        pinned_control_plane_pubkey_hex: signer.public_key_hex(),
        work_root: tmp.path().join("worker-tls"),
        makefast_config: mf_cfg,
    }
    .with_root_certificate_pem(TEST_ROOT_CA_PEM.as_bytes());

    let worker = ClusterAgentWorker::new(
        worker_cfg,
        ReceiptSigner::generate(),
        Arc::clone(&state_store),
    )
    .expect("construct TLS worker");

    let outcome = worker
        .poll_and_execute_once()
        .await
        .expect("HTTPS poll_and_execute_once succeeded")
        .expect("claimed HTTPS job");
    assert_eq!(outcome.job_id, "job-https-tls-1");
    assert!(outcome.envelope_verified);
    assert!(outcome.succeeded);
    assert_eq!(claim_count.load(Ordering::SeqCst), 1);
    assert_eq!(complete_count.load(Ordering::SeqCst), 1);

    // 3. Direct `ControlPlaneClient::with_root_certificate_pem` receives `204 No Content` (`None`).
    let pinned_client = ControlPlaneClient::new(&https_origin, "tls-secret-token")
        .unwrap()
        .with_root_certificate_pem(TEST_ROOT_CA_PEM.as_bytes())
        .expect("attach custom root PEM");
    let second_poll = pinned_client
        .claim_signed_job("tls-worker-1")
        .await
        .expect("second HTTPS poll");
    assert!(second_poll.is_none());
}
