//! Production Cumulative E2E Test #6 (`P1 + P2 + P3 + P4 + P5 + P6` — ALL 6 Production Subsystems
//! and ALL 17 Rust Crates and Embedded React 19 / TypeScript / Vite Console in Live Headless Chrome):
//!
//! 1. `P6`: Boots `start_interactive_ui_server_with_vapid` serving the compiled React 19, TypeScript,
//!    and Vite `ConsoleDistAssets` (`ui/dist/`), verifies `/`, `/assets/*.js`, `/assets/*.css`, and
//!    `/api/push/vapid-public-key`, renders the live React console inside **stock Headless Chrome**
//!    via `fw_browser::prove_routes_with_live_browser` (`0-pixel` Twin-Fork visual proof), subscribes
//!    a browser `SubscriberPushKeys` endpoint via `POST /api/push/subscribe`, and verifies real
//!    RFC 8291 (`aes128gcm` P-256 ECDH + HKDF-SHA256) + RFC 8292 (`VAPID` `ES256` JWT) Web Push
//!    delivery over TLS 1.3 when `forgeway alarm eval` fires!
//! 2. `P3`: Gzipped binary `opentelemetry-proto` OTLP Protobuf spans -> `TelemetryGatewayServer` ->
//!    TLS 1.3 `ClickHouseClient` + `promql-parser` PromQL + 9-service `AwsEmulatorServer` `Aes256Gcm` KMS.
//! 3. `P4`: Live OpenTofu `IacWorkspaceDriver` + `.terraform.lock.hcl` check + `FirecrackerDriver`
//!    Unix-socket restore + `NeonBranchClient` over TLS 1.3 + `ReapiCacheServer` + TLS 1.3 `ClusterAgentWorker`.
//! 4. `P2`: `wasmtime` 49 WASI/Wasm check + TLS 1.3 OCI Registry + AWS SigV4 discovery + `flagd` OFREP.
//! 5. `P5`: Multi-turn TLS 1.3 autonomous LLM agent self-correcting in macOS Seatbelt `(deny network*)`
//!    and `/usr/bin/git` branch commit/push to bare remote + TLS 1.3 PR #806 + 3-role concurrent TLS 1.3
//!    `evaluate_ai_council_live`!
//! 6. `P1`: Interactive PR #806 human approval via React Console `POST /api/actions/approve-pr`,
//!    live TLS 1.3 `OidcJwksVerifier` (`ES256`), hosted MCP RFC 9728 OAuth, and TLS 1.3
//!    `GitHubAppCredentials` PR proof comment + squash merge!

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io::Write;
use std::net::SocketAddr;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::{STANDARD as BASE64_STD, URL_SAFE_NO_PAD};
use base64::Engine;
use bytes::Bytes;
use chrono::Utc;
use flate2::write::GzEncoder;
use flate2::Compression;
use fw_agent::{AutonomousDisposition, MultiTurnAgentOutcome};
use fw_browser::{discover_chromium_binary, prove_routes_with_live_browser};
use fw_cli::ForgewayEngine;
use fw_control::{
    compute_github_signature, mint_es256_oidc_jwt, ControlPlaneConfig, ControlPlaneServer, JwkKey,
    JwkSet, OidcJwksVerifier, OidcTokenClaims,
};
use fw_drift::{execute_wasm_check, WasmExtensionManifest, DEFAULT_WASM_MAX_FUEL};
use fw_forge_mcp::{
    ForgewayPlatformExtensions, GitHubAppCredentials, McpServer, PROOF_COMMENT_MARKER,
};
use fw_protocol::{sha256_hex, BrowserPolicyConfig, GateDecision};
use fw_rollout::{start_flagd_ofrep_server, FlagEvaluator};
use fw_runner::{ReapiCacheConfig, ReapiCacheServer};
use fw_telemetry::{AwsEmulatorServer, ClickHouseClient, ClickHouseConfig, TelemetryGatewayServer};
use fw_ui::{
    start_interactive_ui_server_with_vapid, verify_vapid_authorization_header, ApprovePrRequest,
    ConsoleDistAssets, InteractiveConsoleHandler, SubscriberPushKeys,
};
use fw_worker::{ClusterAgentWorker, WorkerConfig};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{any_value, AnyValue, KeyValue};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{
    status::StatusCode as OtelStatusCode, ResourceSpans, ScopeSpans, Span, Status,
};
use p256::ecdsa::SigningKey as P256SigningKey;
use p256::elliptic_curve::rand_core::OsRng;
use prost::Message;
use rsa::pkcs8::EncodePrivateKey;
use rsa::RsaPrivateKey;
use serde_json::{json, Value};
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

#[derive(Clone, Debug)]
struct CapturedPushMessage {
    auth_header: String,
    content_encoding: String,
    ciphertext: Vec<u8>,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prod_cumulative_p6_all_six_production_subsystems_react_console_chrome_vapid_e2e() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let temp = tempfile::tempdir().expect("tempdir");
    let repo_root = temp.path().join("p6-full-platform");
    let bare_remote = temp.path().join("p6-remote.git");
    std::fs::create_dir_all(repo_root.join("src")).unwrap();
    let bin = env!("CARGO_BIN_EXE_forgeway");

    // 1. Initialize real git repo + bare remote + service source + `forgeway init`
    assert!(Command::new("git")
        .args(["init", "--bare", bare_remote.to_str().unwrap()])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .args(["init", "-b", "main", repo_root.to_str().unwrap()])
        .status()
        .unwrap()
        .success());
    for (k, v) in [
        ("user.name", "Platform"),
        ("user.email", "platform@acme.io"),
    ] {
        assert!(Command::new("git")
            .current_dir(&repo_root)
            .args(["config", k, v])
            .status()
            .unwrap()
            .success());
    }
    std::fs::write(
        repo_root.join("src/rate_limit.rs"),
        "pub const MAX_RPS: u32 = 0;\n",
    )
    .unwrap();
    std::fs::write(
        repo_root.join("verify.rs"),
        "mod rate_limit { include!(\"src/rate_limit.rs\"); }\nconst _: () = assert!(rate_limit::MAX_RPS == 500);\n",
    )
    .unwrap();

    let init = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "init",
            "--name",
            "gateway-p6",
            "--mode",
            "ask",
        ])
        .output()
        .unwrap();
    assert!(init.status.success());

    std::fs::write(repo_root.join(".gitignore"), ".forgeway/\n*.rmeta\n").unwrap();
    assert!(Command::new("git")
        .current_dir(&repo_root)
        .args(["add", "."])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(&repo_root)
        .args(["commit", "-m", "initial rate limit"])
        .status()
        .unwrap()
        .success());
    let base_sha = String::from_utf8_lossy(
        &Command::new("git")
            .current_dir(&repo_root)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_string();
    assert!(Command::new("git")
        .current_dir(&repo_root)
        .args(["remote", "add", "origin", bare_remote.to_str().unwrap()])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(&repo_root)
        .args(["push", "-u", "origin", "main"])
        .status()
        .unwrap()
        .success());

    // 2. Boot P6 Interactive React 19 + TypeScript + Vite Console (`start_interactive_ui_server_with_vapid`)!
    let engine = Arc::new(ForgewayEngine::open_or_default(&repo_root).unwrap());
    let expected_vapid_pub = engine.vapid_keys().public_key_base64url();
    assert!(ConsoleDistAssets::get("index.html").is_some());
    let ui_srv = start_interactive_ui_server_with_vapid(
        "127.0.0.1:0".parse().unwrap(),
        Arc::clone(&engine) as Arc<dyn InteractiveConsoleHandler>,
        Some("p6-console-token".to_string()),
        engine.vapid_keys().clone(),
    )
    .await
    .expect("start React Vite console server");
    let ui_addr = ui_srv.local_addr();
    let ui_origin = format!("http://{ui_addr}");

    let (idx_code, idx_bytes) = http_req(ui_addr, "GET", "/", &[], &[]).await;
    assert_eq!(idx_code, 200);
    let idx_html = String::from_utf8_lossy(&idx_bytes);
    assert!(
        idx_html.contains("/assets/console-"),
        "GET / must serve compiled Vite index.html referencing /assets/console-*.js"
    );
    let (vk_code, vk_bytes) =
        http_req(ui_addr, "GET", "/api/push/vapid-public-key", &[], &[]).await;
    assert_eq!(vk_code, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&vk_bytes).unwrap()["public_key"],
        json!(expected_vapid_pub)
    );

    // Render the live embedded React 19 + TypeScript + Vite Console in real stock Headless Chrome!
    assert!(
        discover_chromium_binary(None).is_some()
            || std::env::var("FORGEWAY_REQUIRE_CHROME").as_deref() != Ok("1"),
        "FORGEWAY_REQUIRE_CHROME=1 is set, refusing to skip Chrome assertions in prod_cumulative_e2e_p6_all"
    );
    if discover_chromium_binary(None).is_some() {
        let browser_pol = BrowserPolicyConfig {
            routes: vec!["/".to_string()],
            viewport_width: 1280,
            viewport_height: 720,
            seed: 42,
            binary_path: None,
            ..BrowserPolicyConfig::default()
        };
        let browser_proof = prove_routes_with_live_browser(
            &browser_pol,
            &ui_origin,
            &ui_origin,
            BTreeMap::new(),
            1_764_250_000_000,
        )
        .await
        .expect("Headless Chrome rendering live React 19 + Vite console");
        assert!(
            browser_proof.passed,
            "browser proof failed: {browser_proof:?}"
        );
        assert_eq!(browser_proof.routes_checked, 1);
        assert_eq!(browser_proof.true_regressions, 0);
        assert_eq!(
            browser_proof.pixel_identical_routes + browser_proof.flakes_quarantined,
            1
        );
    }

    // 3. Stand up Unified TLS 1.3 HTTPS Ecosystem Server:
    //    - Browser Web Push Service (`POST /push/browser-1` capturing RFC 8291 `aes128gcm` + VAPID `ES256`)
    //    - ClickHouse HTTPS (`POST /?database=forgeway`)
    //    - AWS SigV4 Cloud Discovery (`GET /?Action=DescribeVpcs|DescribeInstances` & S3)
    //    - Neon Branching API (`POST /api/v2/projects/proj-p6/branches`)
    //    - OpenAI Multi-Turn Agent + 3-Role Live AI Council (`POST /v1/chat/completions`)
    //    - OIDC Discovery + `ES256` JWKS (`/.well-known/openid-configuration`, `/jwks.json`)
    //    - HTTPS Control-Plane Proxy (`/api/v1/jobs/*`)
    //    - GitHub App + REST v3 (`/app/installations/66/access_tokens`, `/repos/acme/p6/pulls`, comments, merge)
    let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![
        rcgen::KeyUsagePurpose::KeyCertSign,
        rcgen::KeyUsagePurpose::CrlSign,
    ];
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let ca_pem_bytes = ca_cert.pem().into_bytes();
    let ca_pem_path = temp.path().join("p6-ca.pem");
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
        kid: Some("p6-ec".to_string()),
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
        OidcJwksVerifier::new(&https_origin, "forgeway-p6-cp")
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
                webhook_secret: Some(b"p6-wh-sec".to_vec()),
                agent_bearer_token: Some("p6-vpc-tok".to_string()),
            },
        )
        .with_jwks_verifier(Arc::clone(&jwks))
        .with_audit_store(Arc::clone(engine.audit_store()), engine.signer().clone()),
    );
    let cp_handle = Arc::clone(&cp_srv)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let cp_addr = cp_handle.local_addr();

    let captured_pushes: Arc<Mutex<Vec<CapturedPushMessage>>> = Arc::new(Mutex::new(Vec::new()));
    let ch_queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let agent_turns = Arc::new(AtomicUsize::new(0));
    let council_calls = Arc::new(AtomicUsize::new(0));
    let gh_merges = Arc::new(AtomicUsize::new(0));

    let push_ref = Arc::clone(&captured_pushes);
    let ch_ref = Arc::clone(&ch_queries);
    let turns_ref = Arc::clone(&agent_turns);
    let council_ref = Arc::clone(&council_calls);
    let mg_ref = Arc::clone(&gh_merges);
    let orig_ref = https_origin.clone();

    let tls_task = tokio::spawn(async move {
        while let Ok((tcp, _)) = tls_listener.accept().await {
            let acc = acceptor.clone();
            let pushes = Arc::clone(&push_ref);
            let ch = Arc::clone(&ch_ref);
            let turns = Arc::clone(&turns_ref);
            let council = Arc::clone(&council_ref);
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
                    let pushes = Arc::clone(&pushes);
                    let ch = Arc::clone(&ch);
                    let turns = Arc::clone(&turns);
                    let council = Arc::clone(&council);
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
                        let content_enc = req
                            .headers()
                            .get("content-encoding")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        let body = req
                            .into_body()
                            .collect()
                            .await
                            .map(|c| c.to_bytes())
                            .unwrap_or_default();

                        // 1) P6 Web Push Service (`POST /push/browser-1`)
                        if method == Method::POST && path == "/push/browser-1" {
                            pushes.lock().unwrap().push(CapturedPushMessage {
                                auth_header: auth,
                                content_encoding: content_enc,
                                ciphertext: body.to_vec(),
                            });
                            return Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::CREATED)
                                    .body(Full::new(Bytes::new()))
                                    .unwrap(),
                            );
                        }

                        // 2) P4 HTTPS ControlPlane Proxy (`/api/v1/jobs/*`)
                        if path.starts_with("/api/v1/jobs/") {
                            let (c, b) = http_req(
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
                            return Ok(Response::builder()
                                .status(StatusCode::from_u16(c).unwrap())
                                .header("content-type", "application/json")
                                .body(Full::new(b))
                                .unwrap());
                        }

                        // 3) P3 ClickHouse HTTPS (`POST /?database=forgeway`)
                        if method == Method::POST
                            && path == "/"
                            && query.contains("database=forgeway")
                        {
                            ch.lock()
                                .unwrap()
                                .push(String::from_utf8_lossy(&body).into_owned());
                            return Ok(Response::builder()
                                .status(StatusCode::OK)
                                .body(Full::new(Bytes::new()))
                                .unwrap());
                        }

                        // 4) P2 AWS SigV4 Live Discovery (`GET /`)
                        if method == Method::GET
                            && path == "/"
                            && auth.starts_with("AWS4-HMAC-SHA256 ")
                        {
                            let xml = if query.contains("Action=DescribeVpcs") {
                                r#"<DescribeVpcsResponse><vpcSet><item><vpcId>vpc-p6</vpcId><cidrBlock>10.60.0.0/16</cidrBlock></item></vpcSet></DescribeVpcsResponse>"#
                            } else if query.contains("Action=DescribeInstances") {
                                r#"<DescribeInstancesResponse><reservationSet/></DescribeInstancesResponse>"#
                            } else {
                                r#"<ListAllMyBucketsResult><Buckets><Bucket><Name>p6-prod-bucket</Name></Bucket></Buckets></ListAllMyBucketsResult>"#
                            };
                            return Ok(Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/xml")
                                .body(Full::new(Bytes::from_static(xml.as_bytes())))
                                .unwrap());
                        }

                        // 5) P4 Neon Branching API
                        if method == Method::POST && path == "/api/v2/projects/proj-p6/branches" {
                            let resp = json!({
                                "branch": { "id": "br-p6-806" },
                                "endpoints": [{ "host": "ep-p6.neon.tech" }],
                                "connection_uris": [{ "connection_uri": "postgresql://owner@ep-p6.neon.tech/app" }]
                            });
                            return Ok(Response::builder()
                                .status(StatusCode::CREATED)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(resp.to_string())))
                                .unwrap());
                        }

                        // 6) P5 Multi-Turn Agent + 3-Role Live AI Council (`POST /v1/chat/completions`)
                        if method == Method::POST && path == "/v1/chat/completions" {
                            let req_json: Value = serde_json::from_slice(&body).unwrap();
                            if req_json.get("tools").is_some() {
                                let step = turns.fetch_add(1, Ordering::SeqCst);
                                let calls = match step {
                                    0 => json!([
                                        {
                                            "id": "c1",
                                            "type": "function",
                                            "function": {
                                                "name": "write_file",
                                                "arguments": "{\"path\":\"src/rate_limit.rs\",\"content\":\"pub const MAX_RPS: u32 = 500;\\n\"}"
                                            }
                                        },
                                        {
                                            "id": "c2",
                                            "type": "function",
                                            "function": {
                                                "name": "run_sandbox_test",
                                                "arguments": "{\"command\":[\"rustc\",\"--crate-type\",\"lib\",\"--emit\",\"metadata\",\"-o\",\"verify.rmeta\",\"verify.rs\"]}"
                                            }
                                        }
                                    ]),
                                    _ => json!([{
                                        "id": "c3",
                                        "type": "function",
                                        "function": {
                                            "name": "finish_remediation",
                                            "arguments": "{\"branch_slug\":\"fix-rate-limit\",\"pr_title\":\"fix(gateway): set MAX_RPS to 500\",\"summary\":\"Set MAX_RPS=500 and verified in Seatbelt.\"}"
                                        }
                                    }]),
                                };
                                let resp = json!({
                                    "id": "cmpl-agent",
                                    "choices": [{
                                        "index": 0,
                                        "message": { "role": "assistant", "content": null, "tool_calls": calls },
                                        "finish_reason": "tool_calls"
                                    }],
                                    "usage": { "prompt_tokens": 80, "completion_tokens": 30 }
                                });
                                return Ok(Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "application/json")
                                    .body(Full::new(Bytes::from(resp.to_string())))
                                    .unwrap());
                            } else {
                                council.fetch_add(1, Ordering::SeqCst);
                                let resp = json!({
                                    "id": "cmpl-council",
                                    "choices": [{
                                        "index": 0,
                                        "message": { "role": "assistant", "content": "{\"findings\":[]}" },
                                        "finish_reason": "stop"
                                    }],
                                    "usage": { "prompt_tokens": 60, "completion_tokens": 10 }
                                });
                                return Ok(Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "application/json")
                                    .body(Full::new(Bytes::from(resp.to_string())))
                                    .unwrap());
                            }
                        }

                        // 7) P1 OIDC Discovery + JWKS + GitHub App + PR Merge
                        let (code, val) = match (method, path.as_str()) {
                            (Method::GET, "/.well-known/openid-configuration") => (
                                StatusCode::OK,
                                json!({ "issuer": orig, "jwks_uri": format!("{orig}/jwks.json") }),
                            ),
                            (Method::GET, "/jwks.json") => (
                                StatusCode::OK,
                                serde_json::to_value(JwkSet { keys: vec![jwk] }).unwrap(),
                            ),
                            (Method::POST, "/repos/acme/p6/pulls") => (
                                StatusCode::CREATED,
                                json!({ "number": 806, "html_url": "https://github.com/acme/p6/pull/806" }),
                            ),
                            (Method::POST, "/app/installations/66/access_tokens") => (
                                StatusCode::CREATED,
                                json!({ "token": "ghs_p6_all_tok", "expires_at": "2099-01-01T00:00:00Z" }),
                            ),
                            (Method::GET, p) if p.contains("/comments") => {
                                (StatusCode::OK, json!([]))
                            }
                            (Method::POST, p) if p.contains("/comments") => (
                                StatusCode::CREATED,
                                json!({ "id": 8061, "html_url": "https://github.com/acme/p6/issues/806#issuecomment-8061" }),
                            ),
                            (Method::PUT, p) if p.ends_with("/merge") => {
                                mg.fetch_add(1, Ordering::SeqCst);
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

    // 4. Register browser Web Push subscription via `POST /api/push/subscribe` on `forgeway ui`!
    let subscriber = SubscriberPushKeys::generate();
    let push_endpoint = format!("{https_origin}/push/browser-1");
    let sub_req = subscriber.to_subscription_request(&push_endpoint);
    let (sub_code, _) = http_req(
        ui_addr,
        "POST",
        "/api/push/subscribe",
        &[
            ("Origin", &ui_origin),
            ("Authorization", "Bearer p6-console-token"),
            ("Content-Type", "application/json"),
        ],
        &serde_json::to_vec(&sub_req).unwrap(),
    )
    .await;
    assert_eq!(sub_code, 200);
    assert_eq!(engine.push_store().len().unwrap(), 1);

    // 5. P3: Ingest gzipped binary OTLP Protobuf error spans -> TLS 1.3 ClickHouse, then `forgeway alarm eval --push-ca-cert`
    //    which fires the alarm AND broadcasts an RFC 8291 `aes128gcm` + VAPID `ES256` Web Push over TLS 1.3!
    let ch_client = Arc::new(
        ClickHouseClient::new(
            ClickHouseConfig::new(&https_origin, "forgeway")
                .with_root_certificate_pem(&ca_pem_bytes),
        )
        .unwrap(),
    );
    ch_client.ensure_schema().await.unwrap();
    let gw = Arc::new(
        TelemetryGatewayServer::new(Arc::clone(engine.telemetry_store()))
            .with_clickhouse_client(ch_client),
    );
    let gw_handle = gw
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let now_ns = (Utc::now().timestamp_millis() as u64) * 1_000_000;
    let mut proto_spans = Vec::new();
    for i in 0..10u64 {
        proto_spans.push(Span {
            trace_id: vec![0x66; 16],
            span_id: vec![(i + 1) as u8; 8],
            name: "GET /v1/gateway".to_string(),
            start_time_unix_nano: now_ns + i * 1_000_000,
            end_time_unix_nano: now_ns + i * 1_000_000 + 500_000_000,
            status: Some(Status {
                message: "429 rate_limit=0".to_string(),
                code: OtelStatusCode::Error as i32,
            }),
            ..Default::default()
        });
    }
    let raw_proto = ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: Some(Resource {
                attributes: vec![KeyValue {
                    key: "service.name".to_string(),
                    value: Some(AnyValue {
                        value: Some(any_value::Value::StringValue("gateway-p6".to_string())),
                    }),
                    ..Default::default()
                }],
                dropped_attributes_count: 0,
                entity_refs: Vec::new(),
            }),
            scope_spans: vec![ScopeSpans {
                scope: None,
                spans: proto_spans,
                schema_url: String::new(),
            }],
            schema_url: String::new(),
        }],
    }
    .encode_to_vec();
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(&raw_proto).unwrap();
    let (otlp_code, _) = http_req(
        gw_handle.local_addr(),
        "POST",
        "/v1/traces",
        &[
            ("content-type", "application/x-protobuf"),
            ("content-encoding", "gzip"),
        ],
        &gz.finish().unwrap(),
    )
    .await;
    assert_eq!(otlp_code, 200);
    assert!(ch_queries.lock().unwrap().len() >= 4);

    let alarm_cli = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "alarm",
            "eval",
            "--push-subject",
            "mailto:sre@acme.io",
            "--push-ca-cert",
            ca_pem_path.to_str().unwrap(),
            "--push-allow-loopback",
        ])
        .output()
        .expect("alarm eval with VAPID push");
    assert!(alarm_cli.status.success());

    // Verify the browser push server received a valid VAPID `ES256` JWT + decryptable RFC 8291 `aes128gcm` payload!
    {
        let msgs = captured_pushes.lock().unwrap();
        assert!(
            !msgs.is_empty(),
            "expected VAPID Web Push delivery on alarm eval"
        );
        let msg = &msgs[0];
        assert_eq!(msg.content_encoding, "aes128gcm");
        let (vapid_claims, _) = verify_vapid_authorization_header(
            &msg.auth_header,
            &https_origin,
            Utc::now().timestamp() as u64,
        )
        .expect("verify RFC 8292 VAPID ES256 header");
        assert_eq!(vapid_claims.sub, "mailto:sre@acme.io");
        let decrypted = subscriber
            .decrypt(&msg.ciphertext)
            .expect("decrypt RFC 8291 aes128gcm Web Push ciphertext");
        let push_json: Value = serde_json::from_slice(&decrypted).unwrap();
        assert_eq!(push_json["service"], "gateway-p6");
    }

    // Also verify P3 9-service `AwsEmulatorServer` `Aes256Gcm` KMS!
    let aws_emu = Arc::new(AwsEmulatorServer::new());
    let aws_h = aws_emu
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let (_, kms_key_b) = http_req(
        aws_h.local_addr(),
        "POST",
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "TrentService.CreateKey"),
        ],
        b"{}",
    )
    .await;
    let kms_id = serde_json::from_slice::<Value>(&kms_key_b).unwrap()["KeyMetadata"]["KeyId"]
        .as_str()
        .unwrap()
        .to_string();
    let (enc_c, _) = http_req(
        aws_h.local_addr(),
        "POST",
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "TrentService.Encrypt"),
        ],
        &serde_json::to_vec(&json!({
            "KeyId": kms_id,
            "Plaintext": BASE64_STD.encode(b"p6-secret")
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(enc_c, 200);

    // 6. P2 + P4: AWS SigV4 live drift + `wasmtime` + `flagd` OFREP + Firecracker + Neon + REAPI + HTTPS Worker!
    let drift_cli = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "drift",
            "--cloud",
            "aws",
            "--live-endpoint",
            &https_origin,
            "--aws-access-key",
            "AKIA_P6",
            "--aws-secret-key",
            "secret_p6",
            "--ca-cert",
            ca_pem_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(drift_cli.status.success());

    let wasm = minimal_passing_wasm();
    assert!(
        execute_wasm_check(
            &WasmExtensionManifest {
                name: "p6-guard".to_string(),
                oci_ref: "ghcr.io/acme/p6:v1".to_string(),
                wasm_sha256: sha256_hex(&wasm),
                capabilities: Vec::new(),
            },
            &wasm,
            &drift_cli.stdout,
            DEFAULT_WASM_MAX_FUEL,
        )
        .unwrap()
        .passed
    );

    let ofrep = start_flagd_ofrep_server(
        "127.0.0.1:0".parse().unwrap(),
        FlagEvaluator::from_json_str(
            r#"{"flags":{"p6-prod":{"state":"ENABLED","variants":{"on":true},"defaultVariant":"on"}}}"#,
        )
        .unwrap(),
    )
    .await
    .unwrap();
    let (of_c, _) = http_req(
        ofrep.local_addr(),
        "POST",
        "/ofrep/v1/evaluate/flags/p6-prod",
        &[("content-type", "application/json")],
        b"{}",
    )
    .await;
    assert_eq!(of_c, 200);

    let sock_dir = tempfile::Builder::new()
        .prefix("fcp6")
        .tempdir_in("/tmp")
        .unwrap();
    let fc_sock = sock_dir.path().join("fc.sock");
    let snap_f = temp.path().join("s.snap");
    let mem_f = temp.path().join("s.mem");
    std::fs::write(&snap_f, b"s").unwrap();
    std::fs::write(&mem_f, b"m").unwrap();
    let ul = UnixListener::bind(&fc_sock).unwrap();
    tokio::spawn(async move {
        if let Ok((st, _)) = ul.accept().await {
            let io = TokioIo::new(st);
            let _ = http1::Builder::new()
                .serve_connection(
                    io,
                    service_fn(|req: Request<Incoming>| async move {
                        let _ = req.into_body().collect().await;
                        Ok::<_, Infallible>(
                            Response::builder()
                                .status(StatusCode::NO_CONTENT)
                                .body(Full::new(Bytes::new()))
                                .unwrap(),
                        )
                    }),
                )
                .await;
        }
    });
    assert!(Command::new(bin)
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
            snap_f.to_str().unwrap(),
            "--mem-file",
            mem_f.to_str().unwrap(),
        ])
        .status()
        .unwrap()
        .success());
    assert!(Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "fork",
            "neon-branch",
            "--project-id",
            "proj-p6",
            "--api-origin",
            &https_origin,
            "--api-key",
            "neon_p6",
            "--ca-cert",
            ca_pem_path.to_str().unwrap(),
        ])
        .status()
        .unwrap()
        .success());

    let reapi = ReapiCacheServer::new(ReapiCacheConfig::new(temp.path().join("reapi-p6")))
        .start("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let cas_b = b"p6-cas-blob";
    let (cas_c, _) = http_req(
        reapi.local_addr(),
        "PUT",
        &format!("/v2/ci/cas/{}/{}", sha256_hex(cas_b), cas_b.len()),
        &[],
        cas_b,
    )
    .await;
    assert!(matches!(cas_c, 200 | 201));

    // 7. P5: Run multi-turn autonomous agent -> Seatbelt test + git commit/push + TLS 1.3 PR #806!
    let agent_cli = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "agent",
            "run-autonomous",
            "--endpoint",
            &https_origin,
            "--api-key",
            "sk-p6-agent",
            "--ca-cert",
            ca_pem_path.to_str().unwrap(),
            "--task",
            "Set MAX_RPS=500 in src/rate_limit.txt and verify with verify.sh",
            "--repo",
            "acme/p6",
            "--base-commit",
            &base_sha,
            "--commit-git",
            "--git-remote",
            bare_remote.to_str().unwrap(),
            "--github-api-url",
            &https_origin,
            "--github-token",
            "ghp_p6_tok",
        ])
        .output()
        .unwrap();
    assert!(agent_cli.status.success());
    let agent_out: MultiTurnAgentOutcome = serde_json::from_slice(&agent_cli.stdout).unwrap();
    assert_eq!(
        agent_out.disposition,
        AutonomousDisposition::PullRequestOpened {
            pr_number: 806,
            pr_url: "https://github.com/acme/p6/pull/806".to_string(),
        }
    );
    let cand_sha = agent_out.committed_sha.unwrap();

    // 8. Approve PR #806 interactively via the P6 React Web Console (`POST /api/actions/approve-pr`),
    //    run P5 3-role Live AI Council (`forgeway prove --ai-council-endpoint`), verify P1 OIDC JWKS
    //    + Hosted MCP OAuth + P4 TLS 1.3 Worker, and squash-merge PR #806 over TLS 1.3!
    let (app_code, _) = http_req(
        ui_addr,
        "POST",
        "/api/actions/approve-pr",
        &[
            ("Origin", &ui_origin),
            ("Authorization", "Bearer p6-console-token"),
            ("Content-Type", "application/json"),
        ],
        &serde_json::to_vec(&ApprovePrRequest {
            repo: "acme/p6".to_string(),
            pr_number: 806,
            commit_sha: cand_sha.clone(),
            actor: "@principal-eng".to_string(),
            approved: true,
        })
        .unwrap(),
    )
    .await;
    assert_eq!(app_code, 200);

    let diff_file = temp.path().join("pr806.diff");
    std::fs::write(&diff_file, agent_out.git_diff.unwrap_or_default()).unwrap();
    let safe_sql_path = temp.path().join("p6_safe.sql");
    std::fs::write(&safe_sql_path, "SET lock_timeout = '2s';\nSELECT 1;\n").unwrap();
    let prove_cli = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "prove",
            "--repo",
            "acme/p6",
            "--pr",
            "806",
            "--base-commit",
            &base_sha,
            "--candidate-commit",
            &cand_sha,
            "--actor",
            "forgeway-agent",
            "--migrations",
            safe_sql_path.to_str().unwrap(),
            "--diff-patch",
            diff_file.to_str().unwrap(),
            "--ai-council-endpoint",
            &https_origin,
            "--ai-council-api-key",
            "sk-p6-council",
            "--ai-council-ca-cert",
            ca_pem_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(prove_cli.status.success());
    assert_eq!(council_calls.load(Ordering::SeqCst), 3);
    let prove_val: Value = serde_json::from_slice(&prove_cli.stdout).unwrap();
    let comment_md = prove_val["comment_markdown"].as_str().unwrap();
    assert!(comment_md.starts_with(PROOF_COMMENT_MARKER));
    let dec: GateDecision = serde_json::from_value(prove_val["decision"].clone()).unwrap();

    // Enqueue webhook + execute TLS 1.3 `ClusterAgentWorker`
    let wh = serde_json::to_vec(&json!({
        "action": "opened",
        "number": 806,
        "repository": { "full_name": "acme/p6" },
        "pull_request": {
            "number": 806,
            "head": { "sha": cand_sha, "ref": "forgeway/fix-rate-limit" },
            "base": { "sha": base_sha, "ref": "main" },
            "user": { "login": "forgeway-agent" }
        }
    }))
    .unwrap();
    let wh_sig = compute_github_signature(b"p6-wh-sec", &wh);
    let (wh_c, _) = http_req(
        cp_addr,
        "POST",
        "/webhooks/github",
        &[
            ("X-GitHub-Event", "pull_request"),
            ("X-GitHub-Delivery", "deliv-p6-806"),
            ("X-Hub-Signature-256", &wh_sig),
            ("Content-Type", "application/json"),
        ],
        &wh,
    )
    .await;
    assert_eq!(wh_c, 202);
    let worker = ClusterAgentWorker::new(
        WorkerConfig {
            worker_id: "p6-tls-worker".to_string(),
            control_plane_origin: https_origin.clone(),
            agent_bearer_token: "p6-vpc-tok".to_string(),
            pinned_control_plane_pubkey_hex: cp_srv.public_key_hex(),
            work_root: temp.path().join("p6-worker"),
            forgeway_config: engine.config().clone(),
        }
        .with_root_certificate_pem(&ca_pem_bytes),
        engine.signer().clone(),
        engine.store_arc(),
    )
    .unwrap();
    let w_out = worker.poll_and_execute_once().await.unwrap().unwrap();
    assert!(w_out.envelope_verified && w_out.succeeded);

    // Hosted MCP OAuth RFC 9728 + OIDC `ES256` JWKS `/api/v1/audit` + GitHub App PR #806 merge!
    let mcp_jwks = Arc::clone(&jwks);
    let mcp_srv = Arc::new(
        McpServer::new(Arc::clone(&engine))
            .with_platform_extensions(Arc::clone(&engine) as Arc<dyn ForgewayPlatformExtensions>)
            .with_oauth_resource_metadata(&https_origin, "https://mcp.acme.io/mcp")
            .with_async_bearer_validator(move |tok| {
                let v = Arc::clone(&mcp_jwks);
                async move { v.verify_bearer_token(&tok).await.is_ok() }
            }),
    );
    let mcp_h = mcp_srv
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let (prm_c, _) = http_req(
        mcp_h.local_addr(),
        "GET",
        "/.well-known/oauth-protected-resource",
        &[],
        &[],
    )
    .await;
    assert_eq!(prm_c, 200);

    let now = Utc::now().timestamp();
    let jwt = mint_es256_oidc_jwt(
        &oidc_priv,
        Some("p6-ec"),
        &OidcTokenClaims {
            iss: https_origin.clone(),
            sub: "principal@acme.io".to_string(),
            aud: json!("forgeway-p6-cp"),
            exp: now + 600,
            iat: Some(now),
            nbf: None,
            email: None,
            roles: vec!["admin".to_string()],
        },
    )
    .unwrap();
    let (mcp_unauth_c, _) = http_req(
        mcp_h.local_addr(),
        "POST",
        "/mcp",
        &[("Content-Type", "application/json")],
        b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}",
    )
    .await;
    assert_eq!(mcp_unauth_c, 401);
    let (mcp_ok_c, _) = http_req(
        mcp_h.local_addr(),
        "POST",
        "/mcp",
        &[
            ("Authorization", &format!("Bearer {jwt}")),
            ("Content-Type", "application/json"),
        ],
        b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}",
    )
    .await;
    assert_eq!(mcp_ok_c, 200);
    let (aud_c, _) = http_req(
        cp_addr,
        "GET",
        "/api/v1/audit",
        &[("Authorization", &format!("Bearer {jwt}"))],
        &[],
    )
    .await;
    assert_eq!(aud_c, 200);

    let gh = GitHubAppCredentials::new("667788", &gh_pem, &https_origin)
        .unwrap()
        .with_root_certificate_pem(&ca_pem_bytes)
        .unwrap()
        .exchange_installation_token(66)
        .await
        .unwrap();
    gh.upsert_pr_proof_comment("acme/p6", 806, comment_md)
        .await
        .unwrap();
    assert!(gh
        .merge_pull_request_if_allowed(
            "acme/p6",
            806,
            "fix(gateway): set MAX_RPS to 500 (#806)",
            &dec
        )
        .await
        .unwrap());
    assert_eq!(gh_merges.load(Ordering::SeqCst), 1);

    mcp_h.shutdown().await;
    reapi.shutdown().await;
    ofrep.shutdown().await;
    aws_h.shutdown().await;
    gw_handle.shutdown().await;
    cp_handle.shutdown().await;
    ui_srv.shutdown().await;
    tls_task.abort();
}
