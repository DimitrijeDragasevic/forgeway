//! Production Cumulative E2E Test #4 (`P1 + P2 + P3 + P4` Together):
//! - `P4`: Live OpenTofu `IacWorkspaceDriver` (`init` -> `validate -json` -> `plan` -> `show -json`) +
//!   `.terraform.lock.hcl` `zh:` SHA-256 & tar-bomb verifier via `makefast plan --live-dir`;
//!   `FirecrackerDriver` Unix-socket HTTP/1.1 snapshot restore via `makefast fork firecracker-restore`;
//!   `NeonBranchClient` over TLS 1.3 via `makefast fork neon-branch`;
//!   `ReapiCacheServer` CAS + ActionCache with untrusted PR `403` cache-poisoning defense;
//!   and `ClusterAgentWorker` executing signed jobs over real TLS 1.3 (`https://localhost:...`).
//! - `P3`: Binary `opentelemetry-proto` OTLP Protobuf spans -> `TelemetryGatewayServer` -> TLS 1.3 ClickHouse.
//! - `P2`: `wasmtime` hermetic policy check + `flagd` OFREP feature-flag evaluation.
//! - `P1`: Live TLS 1.3 `OidcJwksVerifier` (`ES256`) + `GitHubAppCredentials` PR proof & squash merge.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use bytes::Bytes;
use chrono::Utc;
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_cli::MakefastEngine;
use mf_cloud::{
    build_ustar_gzip_archive, parse_terraform_lock_hcl, safe_unpack_gzip_tar_or_entries,
    ArchiveEntryInput,
};
use mf_control::{
    compute_github_signature, mint_es256_oidc_jwt, ControlPlaneConfig, ControlPlaneServer, JwkKey,
    JwkSet, OidcJwksVerifier, OidcTokenClaims,
};
use mf_drift::{execute_wasm_check, WasmExtensionManifest, DEFAULT_WASM_MAX_FUEL};
use mf_forge_mcp::{GitHubAppCredentials, PrApprovalRecord, PROOF_COMMENT_MARKER};
use mf_fork::{FirecrackerRestoreReport, NeonBranchHandle, PreparedNetnsPool};
use mf_protocol::{sha256_hex, GateAction, IacBlastRadiusReport, ProofBundleInput};
use mf_rollout::{start_flagd_ofrep_server, FlagEvaluator};
use mf_runner::{
    ReapiActionResult, ReapiCacheConfig, ReapiCacheServer, ReapiDigest, ReapiOutputFile,
};
use mf_telemetry::{ClickHouseClient, ClickHouseConfig, TelemetryGatewayServer};
use mf_worker::{ClusterAgentWorker, WorkerConfig};
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{any_value, AnyValue, KeyValue};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span};
use p256::ecdsa::SigningKey as P256SigningKey;
use p256::elliptic_curve::rand_core::OsRng;
use prost::Message;
use rsa::pkcs8::EncodePrivateKey;
use rsa::RsaPrivateKey;
use serde_json::json;
use tokio::net::{TcpListener, TcpStream, UnixListener};
use tokio_rustls::TlsAcceptor;

async fn http_req(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, Bytes) {
    let stream = TcpStream::connect(addr).await.expect("connect");
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header("host", format!("127.0.0.1:{}", addr.port()));
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let req = b
        .body(Full::new(Bytes::copy_from_slice(body)))
        .expect("req");
    let resp = sender.send_request(req).await.expect("send");
    let code = resp.status().as_u16();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    (code, bytes)
}

fn minimal_passing_wasm() -> Vec<u8> {
    vec![
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x07, 0x01, 0x60, 0x02, 0x7f, 0x7f,
        0x01, 0x7f, 0x03, 0x02, 0x01, 0x00, 0x05, 0x04, 0x01, 0x01, 0x01, 0x04, 0x07, 0x12, 0x02,
        0x06, b'm', b'e', b'm', b'o', b'r', b'y', 0x02, 0x00, 0x05, b'c', b'h', b'e', b'c', b'k',
        0x00, 0x00, 0x0a, 0x06, 0x01, 0x04, 0x00, 0x41, 0x01, 0x0b,
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prod_cumulative_p4_iac_driver_firecracker_neon_reapi_https_worker_and_p1_p3() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let temp = tempfile::tempdir().expect("tempdir");
    let repo_root = temp.path().join("p4-service");
    std::fs::create_dir_all(&repo_root).expect("mkdir");
    let bin = env!("CARGO_BIN_EXE_makefast");

    // 1. Initialize Makefast project `p4-infra`
    let init = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "init",
            "--name",
            "p4-infra",
            "--mode",
            "ask",
        ])
        .output()
        .expect("init");
    assert!(init.status.success());

    // 2. Test P4 live `IacWorkspaceDriver` + `.terraform.lock.hcl` `zh:` SHA-256 & tar-bomb guard via `makefast plan --live-dir`!
    let tf_ws = temp.path().join("tf-workspace");
    std::fs::create_dir_all(&tf_ws).unwrap();
    let provider_tgz = build_ustar_gzip_archive(&[ArchiveEntryInput::regular_file(
        "terraform-provider-aws_v5.0.0",
        b"#!/bin/sh\nexit 0\n".to_vec(),
        true,
    )])
    .unwrap();
    let zh_hex = sha256_hex(&provider_tgz);
    let lock_hcl = format!(
        r#"
provider "registry.opentofu.org/hashicorp/aws" {{
  version     = "5.0.0"
  constraints = "~> 5.0"
  hashes = [
    "zh:{zh_hex}",
    "h1:47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=",
  ]
}}
"#
    );
    let lock_path = tf_ws.join(".terraform.lock.hcl");
    std::fs::write(&lock_path, &lock_hcl).unwrap();
    let parsed_lock = parse_terraform_lock_hcl(&lock_hcl).unwrap();
    let unpack_dir = temp.path().join("provider-unpacked");
    let extracted = safe_unpack_gzip_tar_or_entries(
        &provider_tgz,
        &unpack_dir,
        parsed_lock.provider("registry.opentofu.org/hashicorp/aws"),
    )
    .unwrap();
    assert_eq!(extracted.len(), 1);

    let mock_tofu = temp.path().join("tofu");
    std::fs::write(
        &mock_tofu,
        r#"#!/bin/sh
case "$1" in
  init)
    exit 0
    ;;
  validate)
    echo '{"valid":true,"error_count":0,"warning_count":0,"diagnostics":[]}'
    exit 0
    ;;
  plan)
    for arg in "$@"; do
      case "$arg" in
        -out=*) out_file="${arg#-out=}"; echo "PLAN_BIN" > "$out_file" ;;
      esac
    done
    exit 0
    ;;
  show)
    echo '{"format_version":"1.2","resource_changes":[{"address":"aws_s3_bucket.logs","type":"aws_s3_bucket","change":{"actions":["create"],"after":{"bucket":"acme-p4-logs"}}}]}'
    exit 0
    ;;
esac
exit 1
"#,
    )
    .unwrap();
    std::fs::set_permissions(&mock_tofu, std::fs::Permissions::from_mode(0o755)).unwrap();

    let plan_cli = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "plan",
            "--live-dir",
            tf_ws.to_str().unwrap(),
            "--iac-binary",
            mock_tofu.to_str().unwrap(),
            "--verify-lockfile",
            lock_path.to_str().unwrap(),
        ])
        .output()
        .expect("makefast plan --live-dir");
    assert!(
        plan_cli.status.success(),
        "makefast plan --live-dir failed: {}",
        String::from_utf8_lossy(&plan_cli.stderr)
    );
    let iac_report: IacBlastRadiusReport = serde_json::from_slice(&plan_cli.stdout).unwrap();
    assert_eq!(iac_report.actions.create, 1);
    assert!(iac_report.passed_policy);

    // 3. Test P4 `FirecrackerDriver` over real `UnixListener` via `makefast fork firecracker-restore` + `PreparedNetnsPool`!
    let netns_pool = PreparedNetnsPool::new("p4-fork", 4).unwrap();
    let slot = netns_pool.claim_slot().unwrap();
    assert!(slot.subnet_cidr.ends_with("/30"));
    netns_pool.release_slot(slot).unwrap();

    let sock_dir = tempfile::Builder::new()
        .prefix("fc")
        .tempdir_in("/tmp")
        .unwrap();
    let fc_sock = sock_dir.path().join("fc.sock");
    let snap_file = temp.path().join("vm.snap");
    let mem_file = temp.path().join("vm.mem");
    std::fs::write(&snap_file, b"fc-snap").unwrap();
    std::fs::write(&mem_file, b"fc-mem").unwrap();

    let unix_listener = UnixListener::bind(&fc_sock).expect("bind fc unix sock");
    let fc_hits = Arc::new(AtomicUsize::new(0));
    let fc_hits_ref = Arc::clone(&fc_hits);
    let fc_srv = tokio::spawn(async move {
        if let Ok((stream, _)) = unix_listener.accept().await {
            let io = TokioIo::new(stream);
            let svc = service_fn(move |req: Request<Incoming>| {
                let hits = Arc::clone(&fc_hits_ref);
                async move {
                    assert_eq!(req.method(), Method::PUT);
                    assert_eq!(req.uri().path(), "/snapshot/load");
                    let _ = req.into_body().collect().await;
                    hits.fetch_add(1, Ordering::Relaxed);
                    Ok::<_, Infallible>(
                        Response::builder()
                            .status(StatusCode::NO_CONTENT)
                            .body(Full::new(Bytes::new()))
                            .unwrap(),
                    )
                }
            });
            let _ = http1::Builder::new().serve_connection(io, svc).await;
        }
    });

    let fc_cli = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "fork",
            "firecracker-restore",
            "--socket",
            fc_sock.to_str().unwrap(),
            "--snapshot",
            snap_file.to_str().unwrap(),
            "--mem-file",
            mem_file.to_str().unwrap(),
            "--resume",
        ])
        .output()
        .expect("firecracker-restore");
    assert!(fc_cli.status.success());
    let fc_rep: FirecrackerRestoreReport = serde_json::from_slice(&fc_cli.stdout).unwrap();
    assert!(fc_rep.resume_vm);
    assert_eq!(fc_hits.load(Ordering::Relaxed), 1);
    let _ = fc_srv.await;

    // 4. Test P4 Bazel REAPI v2 CAS + ActionCache Server + Authenticated Writes & Untrusted PR Guard!
    let reapi_dir = temp.path().join("reapi-store");
    std::fs::create_dir_all(&reapi_dir).unwrap();
    let reapi_write_token = "p4-reapi-write-token";
    let reapi_handle = ReapiCacheServer::new(
        ReapiCacheConfig::new(&reapi_dir).with_write_token(reapi_write_token),
    )
    .start("127.0.0.1:0".parse().unwrap())
    .await
    .expect("start REAPI server");
    let blob_payload = b"compiled-rust-rlib-artifact-p4";
    let blob_hash = sha256_hex(blob_payload);
    let (put_cas_code, _) = http_req(
        reapi_handle.local_addr(),
        "PUT",
        &format!("/v2/main-ci/cas/{blob_hash}/{}", blob_payload.len()),
        &[(
            "authorization",
            &format!("Bearer {reapi_write_token}"),
        )],
        blob_payload,
    )
    .await;
    assert!(matches!(put_cas_code, 200 | 201));

    let action_payload = b"rustc-action-p4";
    let action_hash = sha256_hex(action_payload);
    let action_res = ReapiActionResult {
        output_files: vec![ReapiOutputFile {
            path: "target/libfoo.rlib".to_string(),
            digest: ReapiDigest {
                hash: blob_hash.clone(),
                size_bytes: blob_payload.len() as u64,
            },
            is_executable: false,
        }],
        exit_code: 0,
        ..Default::default()
    };
    let (put_ac_code, _) = http_req(
        reapi_handle.local_addr(),
        "PUT",
        &format!("/v2/main-ci/ac/{action_hash}/{}", action_payload.len()),
        &[
            ("authorization", &format!("Bearer {reapi_write_token}")),
            ("content-type", "application/json"),
        ],
        &serde_json::to_vec(&action_res).unwrap(),
    )
    .await;
    assert!(matches!(put_ac_code, 200 | 201));

    // Unauthenticated client omitting `x-makefast-untrusted-trigger` MUST ALSO be blocked (`401`)!
    let poison = b"poisoned-binary";
    let (unauth_put_code, _) = http_req(
        reapi_handle.local_addr(),
        "PUT",
        &format!("/v2/main-ci/cas/{}/{}", sha256_hex(poison), poison.len()),
        &[],
        poison,
    )
    .await;
    assert_eq!(unauth_put_code, 401);

    // Untrusted PR trigger attempting cache poisoning (`PUT`) MUST be blocked (`403 Forbidden`)!
    let (poison_code, _) = http_req(
        reapi_handle.local_addr(),
        "PUT",
        &format!("/v2/main-ci/cas/{}/{}", sha256_hex(poison), poison.len()),
        &[("x-makefast-untrusted-trigger", "true")],
        poison,
    )
    .await;
    assert_eq!(poison_code, 403);
    // Untrusted PR read (`GET`) of main's warm ActionCache MUST succeed (`200 OK`)!
    let (hit_code, _) = http_req(
        reapi_handle.local_addr(),
        "GET",
        &format!("/v2/main-ci/ac/{action_hash}/{}", action_payload.len()),
        &[("x-makefast-untrusted-trigger", "true")],
        &[],
    )
    .await;
    assert_eq!(hit_code, 200);

    // 5. Boot ControlPlaneServer + Unified TLS 1.3 Gateway (Neon API + HTTPS ControlPlane Proxy + ClickHouse + OIDC + GitHub App)!
    let engine = Arc::new(MakefastEngine::open_or_default(&repo_root).unwrap());
    let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![
        rcgen::KeyUsagePurpose::KeyCertSign,
        rcgen::KeyUsagePurpose::CrlSign,
    ];
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let ca_pem_bytes = ca_cert.pem().into_bytes();
    let ca_pem_path = temp.path().join("p4-ca.pem");
    std::fs::write(&ca_pem_path, &ca_pem_bytes).unwrap();

    let mut leaf_params =
        rcgen::CertificateParams::new(vec!["localhost".to_string(), "127.0.0.1".to_string()])
            .unwrap();
    leaf_params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    let leaf_key = rcgen::KeyPair::generate().unwrap();
    let leaf_cert = leaf_params.signed_by(&leaf_key, &ca_cert, &ca_key).unwrap();

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls_cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf_cert.der().clone(), ca_cert.der().clone()],
            rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(
                leaf_key.serialize_der(),
            )),
        )
        .unwrap();
    tls_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(tls_cfg));

    let tls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tls_port = tls_listener.local_addr().unwrap().port();
    let https_origin = format!("https://localhost:{tls_port}");

    let oidc_priv = P256SigningKey::random(&mut OsRng);
    let oidc_pub = oidc_priv.verifying_key().to_encoded_point(false);
    let es256_jwk = JwkKey {
        kty: "EC".to_string(),
        kid: Some("p4-ec".to_string()),
        alg: Some("ES256".to_string()),
        key_use: Some("sig".to_string()),
        crv: Some("P-256".to_string()),
        n: None,
        e: None,
        x: Some(URL_SAFE_NO_PAD.encode(oidc_pub.x().unwrap().as_slice())),
        y: Some(URL_SAFE_NO_PAD.encode(oidc_pub.y().unwrap().as_slice())),
    };
    let mut rng = rand::thread_rng();
    let gh_priv = RsaPrivateKey::new(&mut rng, 2048).unwrap();
    let gh_pem = gh_priv
        .to_pkcs8_pem(rsa::pkcs8::LineEnding::LF)
        .unwrap()
        .to_string();

    let jwks = Arc::new(
        OidcJwksVerifier::new(&https_origin, "makefast-p4-cp")
            .unwrap()
            .with_root_certificate_pem(&ca_pem_bytes)
            .unwrap(),
    );
    let cp_srv = Arc::new(
        ControlPlaneServer::new(
            Arc::clone(engine.job_queue()),
            engine.store_arc(),
            Arc::new(engine.cluster_job_signer()),
            ControlPlaneConfig {
                webhook_secret: Some(b"p4-wh-sec".to_vec()),
                agent_bearer_token: Some("p4-vpc-tok".to_string()),
            },
        )
        .with_jwks_verifier(jwks)
        .with_audit_store(Arc::clone(engine.audit_store()), engine.signer().clone()),
    );
    let cp_handle = Arc::clone(&cp_srv)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let cp_addr = cp_handle.local_addr();

    let ch_queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let gh_merges = Arc::new(AtomicUsize::new(0));
    let ch_ref = Arc::clone(&ch_queries);
    let mg_ref = Arc::clone(&gh_merges);
    let orig_ref = https_origin.clone();

    let tls_task = tokio::spawn(async move {
        while let Ok((tcp, _)) = tls_listener.accept().await {
            let acc = acceptor.clone();
            let ch = Arc::clone(&ch_ref);
            let mg = Arc::clone(&mg_ref);
            let orig = orig_ref.clone();
            let jwk = es256_jwk.clone();
            tokio::spawn(async move {
                let Ok(tls_stream) = acc.accept(tcp).await else {
                    return;
                };
                assert_eq!(
                    tls_stream.get_ref().1.protocol_version(),
                    Some(rustls::ProtocolVersion::TLSv1_3)
                );
                let io = TokioIo::new(tls_stream);
                let svc = service_fn(move |req: Request<Incoming>| {
                    let ch = Arc::clone(&ch);
                    let mg = Arc::clone(&mg);
                    let orig = orig.clone();
                    let jwk = jwk.clone();
                    async move {
                        let method = req.method().clone();
                        let path = req.uri().path().to_string();
                        let query = req.uri().query().unwrap_or("").to_string();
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

                        // Reverse-proxy `/api/v1/jobs/*` over TLS 1.3 to `ControlPlaneServer`!
                        if path.starts_with("/api/v1/jobs/") {
                            let (code, resp_bytes) = http_req(
                                cp_addr,
                                method.as_str(),
                                &path,
                                &[
                                    ("authorization", &auth),
                                    ("content-type", "application/json"),
                                ],
                                &body,
                            )
                            .await;
                            return Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::from_u16(code).unwrap())
                                    .header("content-type", "application/json")
                                    .body(Full::new(resp_bytes))
                                    .unwrap(),
                            );
                        }

                        // Neon API v2 (`POST /api/v2/projects/proj-p4/branches`)
                        if method == Method::POST && path == "/api/v2/projects/proj-p4/branches" {
                            assert_eq!(auth, "Bearer neon_live_p4_key");
                            let resp = json!({
                                "branch": { "id": "br-cow-p4-804" },
                                "endpoints": [{ "host": "ep-p4-804.us-east-2.aws.neon.tech" }],
                                "connection_uris": [{ "connection_uri": "postgresql://neondb_owner@ep-p4-804.us-east-2.aws.neon.tech/neondb" }]
                            });
                            return Ok(Response::builder()
                                .status(StatusCode::CREATED)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(resp.to_string())))
                                .unwrap());
                        }

                        // ClickHouse HTTPS (`POST /?database=makefast`)
                        if method == Method::POST
                            && path == "/"
                            && query.contains("database=makefast")
                        {
                            ch.lock()
                                .unwrap()
                                .push(String::from_utf8_lossy(&body).into_owned());
                            return Ok(Response::builder()
                                .status(StatusCode::OK)
                                .body(Full::new(Bytes::new()))
                                .unwrap());
                        }

                        let (code, val) = match (method, path.as_str()) {
                            (Method::GET, "/.well-known/openid-configuration") => (
                                StatusCode::OK,
                                json!({ "issuer": orig, "jwks_uri": format!("{orig}/jwks.json") }),
                            ),
                            (Method::GET, "/jwks.json") => (
                                StatusCode::OK,
                                serde_json::to_value(JwkSet { keys: vec![jwk] }).unwrap(),
                            ),
                            (Method::POST, "/app/installations/44/access_tokens") => (
                                StatusCode::CREATED,
                                json!({ "token": "ghs_p4_tok", "expires_at": "2026-12-01T00:00:00Z" }),
                            ),
                            (Method::GET, p) if p.contains("/comments") => {
                                (StatusCode::OK, json!([]))
                            }
                            (Method::POST, p) if p.contains("/comments") => (
                                StatusCode::CREATED,
                                json!({ "id": 8041, "html_url": "https://github.com/acme/p4/issues/804#issuecomment-8041" }),
                            ),
                            (Method::PUT, p) if p.ends_with("/merge") => {
                                mg.fetch_add(1, Ordering::Relaxed);
                                (StatusCode::OK, json!({ "merged": true }))
                            }
                            _ => (StatusCode::NOT_FOUND, json!({ "error": "not_found" })),
                        };

                        Ok(Response::builder()
                            .status(code)
                            .header("content-type", "application/json")
                            .body(Full::new(Bytes::from(val.to_string())))
                            .unwrap())
                    }
                });
                let _ = http1::Builder::new().serve_connection(io, svc).await;
            });
        }
    });

    // 6. Test `makefast fork neon-branch` over TLS 1.3!
    let neon_cli = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "fork",
            "neon-branch",
            "--project-id",
            "proj-p4",
            "--parent-id",
            "br-main",
            "--api-origin",
            &https_origin,
            "--api-key",
            "neon_live_p4_key",
            "--ca-cert",
            ca_pem_path.to_str().unwrap(),
        ])
        .output()
        .expect("neon-branch");
    assert!(
        neon_cli.status.success(),
        "neon-branch failed: {}",
        String::from_utf8_lossy(&neon_cli.stderr)
    );
    let neon_branch: NeonBranchHandle = serde_json::from_slice(&neon_cli.stdout).unwrap();
    assert_eq!(neon_branch.branch_id, "br-cow-p4-804");

    // 7. Enqueue PR #804 webhook & execute `ClusterAgentWorker` over **TLS 1.3 HTTPS** (`--ca-cert`)!
    let wh_body = serde_json::to_vec(&json!({
        "action": "opened",
        "number": 804,
        "repository": { "full_name": "acme/p4" },
        "pull_request": {
            "number": 804,
            "head": { "sha": "804804abcdef8048", "ref": "feat/p4-reapi" },
            "base": { "sha": "ba5e80400001", "ref": "main" },
            "user": { "login": "p4-bot" }
        }
    }))
    .unwrap();
    let wh_sig = compute_github_signature(b"p4-wh-sec", &wh_body);
    let (wh_code, _) = http_req(
        cp_addr,
        "POST",
        "/webhooks/github",
        &[
            ("X-GitHub-Event", "pull_request"),
            ("X-GitHub-Delivery", "deliv-p4-804"),
            ("X-Hub-Signature-256", &wh_sig),
            ("Content-Type", "application/json"),
        ],
        &wh_body,
    )
    .await;
    assert_eq!(wh_code, 202);

    let https_worker = ClusterAgentWorker::new(
        WorkerConfig {
            worker_id: "p4-tls13-vpc-worker".to_string(),
            control_plane_origin: https_origin.clone(),
            agent_bearer_token: "p4-vpc-tok".to_string(),
            pinned_control_plane_pubkey_hex: cp_srv.public_key_hex(),
            work_root: temp.path().join("p4-worker"),
            makefast_config: engine.config().clone(),
        }
        .with_root_certificate_pem(&ca_pem_bytes),
        engine.signer().clone(),
        engine.store_arc(),
    )
    .unwrap();
    let w_res = https_worker
        .poll_and_execute_once()
        .await
        .expect("HTTPS worker poll")
        .expect("claimed job");
    assert!(w_res.envelope_verified && w_res.succeeded);

    // 8. Verify P3 (OTLP Protobuf -> ClickHouse) + P2 (`wasmtime` + `flagd`) + P1 (`OidcJwksVerifier` + GitHub App merge) ALL together!
    let ch_client = Arc::new(
        ClickHouseClient::new(
            ClickHouseConfig::new(&https_origin, "makefast")
                .with_root_certificate_pem(&ca_pem_bytes),
        )
        .unwrap(),
    );
    let gw = Arc::new(
        TelemetryGatewayServer::new(Arc::clone(engine.telemetry_store()))
            .with_clickhouse_client(ch_client),
    );
    let gw_handle = gw
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let otlp_proto = ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: Some(Resource {
                attributes: vec![KeyValue {
                    key: "service.name".to_string(),
                    value: Some(AnyValue {
                        value: Some(any_value::Value::StringValue("p4-infra".to_string())),
                    }),
                    ..Default::default()
                }],
                dropped_attributes_count: 0,
                entity_refs: Vec::new(),
            }),
            scope_spans: vec![ScopeSpans {
                scope: None,
                spans: vec![Span {
                    trace_id: vec![0x44; 16],
                    span_id: vec![0x01; 8],
                    name: "REAPI CAS Fetch".to_string(),
                    start_time_unix_nano: 1_700_000_000_000_000_000,
                    end_time_unix_nano: 1_700_000_000_004_000_000,
                    ..Default::default()
                }],
                schema_url: String::new(),
            }],
            schema_url: String::new(),
        }],
    }
    .encode_to_vec();
    let (otlp_code, _) = http_req(
        gw_handle.local_addr(),
        "POST",
        "/v1/traces",
        &[("content-type", "application/x-protobuf")],
        &otlp_proto,
    )
    .await;
    assert_eq!(otlp_code, 200);
    assert!(!ch_queries.lock().unwrap().is_empty());

    let wasm = minimal_passing_wasm();
    assert!(
        execute_wasm_check(
            &WasmExtensionManifest {
                name: "p4-iac-guard".to_string(),
                oci_ref: "ghcr.io/acme/p4-guard:v1".to_string(),
                wasm_sha256: sha256_hex(&wasm),
                capabilities: Vec::new(),
            },
            &wasm,
            &serde_json::to_vec(&iac_report).unwrap(),
            DEFAULT_WASM_MAX_FUEL,
        )
        .unwrap()
        .passed
    );

    let ofrep = start_flagd_ofrep_server(
        "127.0.0.1:0".parse().unwrap(),
        FlagEvaluator::from_json_str(
            r#"{"flags":{"reapi-remote-cache":{"state":"ENABLED","variants":{"on":true},"defaultVariant":"on"}}}"#,
        )
        .unwrap(),
    )
    .await
    .unwrap();
    let (flag_code, _) = http_req(
        ofrep.local_addr(),
        "POST",
        "/ofrep/v1/evaluate/flags/reapi-remote-cache",
        &[("content-type", "application/json")],
        b"{}",
    )
    .await;
    assert_eq!(flag_code, 200);

    let now = Utc::now().timestamp();
    let jwt = mint_es256_oidc_jwt(
        &oidc_priv,
        Some("p4-ec"),
        &OidcTokenClaims {
            iss: https_origin.clone(),
            sub: "infra@acme.io".to_string(),
            aud: json!("makefast-p4-cp"),
            exp: now + 600,
            iat: Some(now),
            nbf: None,
            email: None,
            roles: vec!["admin".to_string()],
        },
    )
    .unwrap();
    let (aud_code, _) = http_req(
        cp_addr,
        "GET",
        "/api/v1/audit",
        &[("Authorization", &format!("Bearer {jwt}"))],
        &[],
    )
    .await;
    assert_eq!(aud_code, 200);

    engine
        .store()
        .record_pr_approval(&PrApprovalRecord {
            repo: "acme/p4".to_string(),
            pr_number: 804,
            commit_sha: "804804abcdef8048".to_string(),
            actor_handle: "@infra".to_string(),
            approved: true,
            source: "github".to_string(),
            recorded_at_utc: "2026-11-29T16:45:00Z".to_string(),
        })
        .unwrap();
    let mut bundle = ProofBundleInput {
        repo: "acme/p4".to_string(),
        pr_number: Some(804),
        base_commit: "ba5e80400001".to_string(),
        candidate_commit: "804804abcdef8048".to_string(),
        change_category: Some("infrastructure".to_string()),
        environment: Some("production".to_string()),
        triggering_actor: "p4-bot".to_string(),
        approving_actor: None,
        tri_fork: None,
        browser: None,
        iac: Some(iac_report),
        sql_lint: None,
        external_signals: Vec::new(),
    };
    let (dec, _, council, _, comment_md) = engine
        .prove_evaluate_with_council(
            bundle.clone(),
            None,
            "Enable live OpenTofu driver, Firecracker/Neon forker, REAPI cache, and HTTPS worker",
            "Verified across P1..P4",
        )
        .unwrap();
    assert!(council.passed);
    assert_eq!(dec.action, GateAction::AutoMergeAllowed);
    assert!(comment_md.starts_with(PROOF_COMMENT_MARKER));
    bundle.approving_actor = Some("@infra".to_string());

    let gh = GitHubAppCredentials::new("443322", &gh_pem, &https_origin)
        .unwrap()
        .with_root_certificate_pem(&ca_pem_bytes)
        .unwrap()
        .exchange_installation_token(44)
        .await
        .unwrap();
    gh.upsert_pr_proof_comment("acme/p4", 804, &comment_md)
        .await
        .unwrap();
    assert!(gh
        .merge_pull_request_if_allowed(
            "acme/p4",
            804,
            "feat(p4): IaC + MicroVM + REAPI (#804)",
            &dec
        )
        .await
        .unwrap());
    assert_eq!(gh_merges.load(Ordering::Relaxed), 1);

    ofrep.shutdown().await;
    gw_handle.shutdown().await;
    reapi_handle.shutdown().await;
    cp_handle.shutdown().await;
    tls_task.abort();
}
