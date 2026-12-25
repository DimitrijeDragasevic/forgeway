//! End-to-end CLI & HTTPS OIDC/JWKS guard tests for `forgeway mcp --http`:
//! 1. `forgeway mcp --http 127.0.0.1:0` without `--token` or `--oauth-issuer` refuses to start (non-zero exit).
//! 2. `forgeway mcp --http 127.0.0.1:0 --oauth-issuer http://insecure.example` and unreachable
//!    `https://127.0.0.1:1/dead` refuse to start (non-zero exit).
//! 3. `forgeway mcp --http 127.0.0.1:0 --oauth-issuer <https_issuer> --oauth-audience <aud> --oauth-ca-cert <pem>`
//!    validates OIDC discovery + JWKS over TLS 1.3 at startup, serves `/.well-known/oauth-protected-resource` (`200 OK`),
//!    rejects unauthenticated and forged-JWT `POST /mcp` (`pr_approve` as `cto`) with `401 Unauthorized`,
//!    and accepts valid IdP-signed JWTs (`200 OK`).

use std::convert::Infallible;
use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use bytes::Bytes;
use chrono::Utc;
use fw_cli::ForgewayEngine;
use fw_control::{mint_es256_oidc_jwt, JwkKey, JwkSet, OidcTokenClaims};
use fw_forge_mcp::OAuthProtectedResourceMetadata;
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use p256::ecdsa::SigningKey as P256SigningKey;
use p256::elliptic_curve::rand_core::OsRng;
use serde_json::{json, Value};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

struct ChildKillGuard {
    child: Child,
}

impl ChildKillGuard {
    fn new(child: Child) -> Self {
        Self { child }
    }
}

impl Drop for ChildKillGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn http_req(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, String, Option<String>) {
    let stream = TcpStream::connect(addr).await.expect("connect to mcp http");
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("http1 handshake");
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
        .expect("build request");
    let resp = sender.send_request(req).await.expect("send request");
    let code = resp.status().as_u16();
    let www_auth = resp
        .headers()
        .get("www-authenticate")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("read body")
        .to_bytes();
    (code, String::from_utf8_lossy(&bytes).into_owned(), www_auth)
}

#[test]
fn cli_mcp_http_refuses_unauthenticated_and_broken_or_insecure_oauth_issuer() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo_root = temp.path().join("mcp-guard-repo");
    std::fs::create_dir_all(&repo_root).expect("mkdir");
    let bin = env!("CARGO_BIN_EXE_forgeway");

    // 1. `mcp --http 127.0.0.1:0` with neither `--token` nor `--oauth-issuer` -> non-zero exit
    let unauth_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "mcp",
            "--http",
            "127.0.0.1:0",
        ])
        .output()
        .expect("run forgeway mcp --http without auth");
    assert!(
        !unauth_out.status.success(),
        "forgeway mcp --http without --token or --oauth-issuer must fail to start"
    );

    // Whitespace-only `--token` -> non-zero exit
    let blank_tok_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "mcp",
            "--http",
            "127.0.0.1:0",
            "--token",
            "   ",
        ])
        .output()
        .expect("run forgeway mcp --http with blank token");
    assert!(
        !blank_tok_out.status.success(),
        "forgeway mcp --http with whitespace token must fail to start"
    );

    // 2a. Non-HTTPS `--oauth-issuer http://insecure.example` -> non-zero exit
    let insecure_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "mcp",
            "--http",
            "127.0.0.1:0",
            "--oauth-issuer",
            "http://insecure.example",
        ])
        .output()
        .expect("run forgeway mcp --http with http:// issuer");
    assert!(
        !insecure_out.status.success(),
        "forgeway mcp --http with non-HTTPS --oauth-issuer must fail to start"
    );

    // 2b. Unreachable `--oauth-issuer https://127.0.0.1:1/dead` -> non-zero exit
    let dead_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "mcp",
            "--http",
            "127.0.0.1:0",
            "--oauth-issuer",
            "https://127.0.0.1:1/dead",
        ])
        .output()
        .expect("run forgeway mcp --http with unreachable issuer");
    assert!(
        !dead_out.status.success(),
        "forgeway mcp --http with unreachable --oauth-issuer must fail to start"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_mcp_http_with_oauth_issuer_enforces_real_oidc_jwks_jwt_verification() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let temp = tempfile::tempdir().expect("tempdir");
    let repo_root = temp.path().join("mcp-oauth-live-repo");
    std::fs::create_dir_all(&repo_root).expect("mkdir");
    let bin = env!("CARGO_BIN_EXE_forgeway");

    let init_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "init",
            "--name",
            "mcp-oauth-svc",
            "--mode",
            "ask",
        ])
        .output()
        .expect("forgeway init");
    assert!(init_out.status.success());

    // Generate P-256 IdP signing key + separate rogue attacker P-256 key
    let idp_es256_priv = P256SigningKey::random(&mut OsRng);
    let idp_es256_pub = idp_es256_priv.verifying_key().to_encoded_point(false);
    let attacker_es256_priv = P256SigningKey::random(&mut OsRng);

    let idp_jwk = JwkKey {
        kty: "EC".to_string(),
        kid: Some("mcp-idp-k1".to_string()),
        alg: Some("ES256".to_string()),
        key_use: Some("sig".to_string()),
        crv: Some("P-256".to_string()),
        n: None,
        e: None,
        x: Some(URL_SAFE_NO_PAD.encode(idp_es256_pub.x().expect("x").as_slice())),
        y: Some(URL_SAFE_NO_PAD.encode(idp_es256_pub.y().expect("y").as_slice())),
    };

    // Local CA + TLS 1.3 leaf cert for `localhost` / `127.0.0.1`
    let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![
        rcgen::KeyUsagePurpose::KeyCertSign,
        rcgen::KeyUsagePurpose::CrlSign,
    ];
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let ca_pem_path = temp.path().join("oidc-ca.pem");
    std::fs::write(&ca_pem_path, ca_cert.pem()).expect("write CA PEM");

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

    let tls_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind TLS IdP");
    let tls_port = tls_listener.local_addr().unwrap().port();
    let issuer_url = format!("https://localhost:{tls_port}");
    let issuer_for_srv = issuer_url.clone();

    let tls_task = tokio::spawn(async move {
        while let Ok((tcp, _)) = tls_listener.accept().await {
            let acc = acceptor.clone();
            let iss = issuer_for_srv.clone();
            let jwk = idp_jwk.clone();
            tokio::spawn(async move {
                let Ok(tls_stream) = acc.accept(tcp).await else {
                    return;
                };
                let io = TokioIo::new(tls_stream);
                let svc = service_fn(move |req: Request<Incoming>| {
                    let iss = iss.clone();
                    let jwk = jwk.clone();
                    async move {
                        let method = req.method().clone();
                        let path = req.uri().path().to_string();
                        let _ = req.into_body().collect().await;
                        let (code, payload) = match (method, path.as_str()) {
                            (Method::GET, "/.well-known/openid-configuration") => (
                                StatusCode::OK,
                                json!({
                                    "issuer": iss,
                                    "jwks_uri": format!("{iss}/jwks.json")
                                }),
                            ),
                            (Method::GET, "/jwks.json") => (
                                StatusCode::OK,
                                serde_json::to_value(JwkSet { keys: vec![jwk] }).unwrap(),
                            ),
                            _ => (StatusCode::NOT_FOUND, json!({ "error": "not found" })),
                        };
                        Ok::<_, Infallible>(
                            Response::builder()
                                .status(code)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(payload.to_string())))
                                .unwrap(),
                        )
                    }
                });
                let _ = http1::Builder::new().serve_connection(io, svc).await;
            });
        }
    });

    let expected_resource = "https://mcp.acme.internal/mcp";
    let expected_audience = "forgeway-mcp-prod";

    let mut child = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "mcp",
            "--http",
            "127.0.0.1:0",
            "--oauth-issuer",
            &issuer_url,
            "--oauth-resource",
            expected_resource,
            "--oauth-audience",
            expected_audience,
            "--oauth-ca-cert",
            ca_pem_path.to_str().unwrap(),
            "--platform-tools",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn forgeway mcp --http with OAuth JWKS");

    let stderr = child.stderr.take().expect("piped stderr");
    let _guard = ChildKillGuard::new(child);

    let (addr_tx, addr_rx) = mpsc::channel::<Result<SocketAddr, String>>();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = String::new();
        let mut sent = false;
        while let Ok(n) = reader.read_line(&mut line) {
            if n == 0 {
                break;
            }
            if !sent {
                if let Some(after) = line.split("listening on http://").nth(1) {
                    if let Some(host_port) = after.trim().strip_suffix("/mcp") {
                        if let Ok(parsed) = host_port.parse::<SocketAddr>() {
                            let _ = addr_tx.send(Ok(parsed));
                            sent = true;
                        }
                    }
                }
            }
            line.clear();
        }
        if !sent {
            let _ = addr_tx.send(Err(
                "forgeway mcp exited before printing listening address".to_string()
            ));
        }
    });

    let mcp_addr = tokio::task::spawn_blocking(move || {
        addr_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("timed out waiting for forgeway mcp HTTP bind")
            .expect("forgeway mcp failed to start")
    })
    .await
    .expect("join stderr reader");

    // 1. Public RFC 9728 discovery `GET /.well-known/oauth-protected-resource` -> 200 OK
    let (prm_status, prm_body, _) = http_req(
        mcp_addr,
        "GET",
        "/.well-known/oauth-protected-resource",
        &[],
        &[],
    )
    .await;
    assert_eq!(prm_status, 200);
    let prm: OAuthProtectedResourceMetadata =
        serde_json::from_str(&prm_body).expect("parse RFC 9728 metadata");
    assert_eq!(prm.resource, expected_resource);
    assert_eq!(prm.authorization_servers, vec![issuer_url.clone()]);

    let pr_approve_rpc = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 10,
        "method": "tools/call",
        "params": {
            "name": "pr_approve",
            "arguments": {
                "repo": "acme/payments",
                "pr_number": 99,
                "commit_sha": "deadbeef99990000",
                "actor": "cto",
                "approved": true
            }
        }
    }))
    .unwrap();

    // 2. Unauthenticated `POST /mcp` (`pr_approve` as `cto`) -> 401 Unauthorized
    let (unauth_code, _, www_auth) = http_req(
        mcp_addr,
        "POST",
        "/mcp",
        &[("Content-Type", "application/json")],
        &pr_approve_rpc,
    )
    .await;
    assert_eq!(unauth_code, 401);
    assert!(
        www_auth
            .as_deref()
            .is_some_and(|h| h.contains("Bearer") && h.contains("resource_metadata=")),
        "expected Bearer resource_metadata challenge, got {www_auth:?}"
    );

    // 3. Forged JWT (signed by rogue key, claiming IdP `kid`, `iss`, and `aud`) -> 401 Unauthorized
    let now = Utc::now().timestamp();
    let forged_jwt = mint_es256_oidc_jwt(
        &attacker_es256_priv,
        Some("mcp-idp-k1"),
        &OidcTokenClaims {
            iss: issuer_url.clone(),
            sub: "attacker@evil.example".to_string(),
            aud: json!(expected_audience),
            exp: now + 600,
            iat: Some(now),
            nbf: None,
            email: None,
            roles: vec!["admin".to_string()],
        },
    )
    .expect("mint forged JWT");

    let (forged_code, _, _) = http_req(
        mcp_addr,
        "POST",
        "/mcp",
        &[
            ("Authorization", &format!("Bearer {forged_jwt}")),
            ("Content-Type", "application/json"),
        ],
        &pr_approve_rpc,
    )
    .await;
    assert_eq!(forged_code, 401);

    // Confirm zero spoofed approvals were persisted before valid authentication
    {
        let check_engine = ForgewayEngine::open_or_default(&repo_root).unwrap();
        let approvals = check_engine.store().list_pr_approvals(99).unwrap();
        assert!(
            approvals.is_empty(),
            "unauthenticated or forged MCP calls must never record PR approvals"
        );
    }

    // 4. Valid IdP-signed JWT matching `iss` and `aud` -> 200 OK!
    let valid_jwt = mint_es256_oidc_jwt(
        &idp_es256_priv,
        Some("mcp-idp-k1"),
        &OidcTokenClaims {
            iss: issuer_url.clone(),
            sub: "cto@acme.io".to_string(),
            aud: json!(expected_audience),
            exp: now + 600,
            iat: Some(now),
            nbf: None,
            email: Some("cto@acme.io".to_string()),
            roles: vec!["cto".to_string()],
        },
    )
    .expect("mint valid JWT");

    let (ok_code, ok_body, _) = http_req(
        mcp_addr,
        "POST",
        "/mcp",
        &[
            ("Authorization", &format!("Bearer {valid_jwt}")),
            ("Content-Type", "application/json"),
        ],
        &pr_approve_rpc,
    )
    .await;
    assert_eq!(
        ok_code, 200,
        "expected 200 OK for valid JWT, got: {ok_body}"
    );
    let rpc_resp: Value = serde_json::from_str(&ok_body).expect("parse MCP JSON-RPC response");
    assert_eq!(rpc_resp["result"]["isError"], false);
    assert_eq!(
        rpc_resp["result"]["structuredContent"]["actor_handle"],
        "cto"
    );

    tls_task.abort();
}
