//! Production Cumulative E2E Test #1 (`P1`: Real TLS 1.3 Forge/Slack, GitHub App RS256 Auth,
//! Live OIDC Discovery + JWKS `RS256`/`ES256` Rotation, Hosted MCP RFC 9728 OAuth, &
//! PostgreSQL Control-Plane Store integrated with `MakefastEngine` + `ClusterAgentWorker`).

use std::convert::Infallible;
use std::net::SocketAddr;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
use mf_control::{
    compute_github_signature, mint_es256_oidc_jwt, mint_rs256_oidc_jwt, verify_action_audit_entry,
    AuditListResponse, ControlPlaneConfig, ControlPlaneServer, JwkKey, JwkSet, OidcJwksVerifier,
    OidcTokenClaims, PostgresControlStore,
};
use mf_forge_mcp::{
    build_forge_http_client, build_slack_pr_approval_blocks, post_slack_webhook_with_client,
    GitHubAppCredentials, MakefastPlatformExtensions, McpServer, OAuthProtectedResourceMetadata,
    PrApprovalRecord, PROOF_COMMENT_MARKER,
};
use mf_protocol::{GateAction, ProofBundleInput, RiskLevel, SqlMigrationLintReport};
use mf_worker::{ClusterAgentWorker, WorkerConfig};
use p256::ecdsa::SigningKey as P256SigningKey;
use p256::elliptic_curve::rand_core::OsRng;
use rsa::pkcs8::EncodePrivateKey;
use rsa::traits::PublicKeyParts;
use rsa::{RsaPrivateKey, RsaPublicKey};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio_rustls::TlsAcceptor;

async fn http_req(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, String) {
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
    (code, String::from_utf8_lossy(&bytes).into_owned())
}

// Minimal PostgreSQL v3 wire-protocol server backing `PostgresControlStore` (`tokio_postgres`)
#[derive(Default)]
struct PgWireState {
    jobs: Vec<Vec<String>>,
    audits: Vec<String>,
}

async fn spawn_pg_wire_server() -> (SocketAddr, Arc<Mutex<PgWireState>>, oneshot::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind pg");
    let addr = listener.local_addr().expect("pg addr");
    let state = Arc::new(Mutex::new(PgWireState::default()));
    let state_ref = Arc::clone(&state);
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                accepted = listener.accept() => {
                    let Ok((mut stream, _)) = accepted else { break };
                    let st = Arc::clone(&state_ref);
                    tokio::spawn(async move {
                        // Read StartupMessage (`len: i32 BE`, `version: i32 BE`, params...)
                        let Ok(startup_len) = stream.read_i32().await else { return };
                        let mut startup_rest = vec![0u8; (startup_len as usize).saturating_sub(4)];
                        if stream.read_exact(&mut startup_rest).await.is_err() { return; }

                        // AuthenticationOk ('R', len=8, 0) + ParameterStatus + ReadyForQuery ('Z', len=5, 'I')
                        let mut init = Vec::new();
                        init.push(b'R');
                        init.extend_from_slice(&8i32.to_be_bytes());
                        init.extend_from_slice(&0i32.to_be_bytes());
                        for (k, v) in [("client_encoding", "UTF8"), ("DateStyle", "ISO, MDY"), ("server_version", "16.4")] {
                            let payload_len = 4 + k.len() + 1 + v.len() + 1;
                            init.push(b'S');
                            init.extend_from_slice(&(payload_len as i32).to_be_bytes());
                            init.extend_from_slice(k.as_bytes());
                            init.push(0);
                            init.extend_from_slice(v.as_bytes());
                            init.push(0);
                        }
                        init.push(b'Z');
                        init.extend_from_slice(&5i32.to_be_bytes());
                        init.push(b'I');
                        let _ = stream.write_all(&init).await;

                        let mut current_sql = String::new();
                        let mut bound_params: Vec<String> = Vec::new();

                        while let Ok(tag) = stream.read_u8().await {
                            let Ok(msg_len) = stream.read_i32().await else { break };
                            let mut payload = vec![0u8; (msg_len as usize).saturating_sub(4)];
                            if stream.read_exact(&mut payload).await.is_err() { break; }

                            match tag {
                                b'X' => break,
                                b'Q' => {
                                    // SimpleQuery (DDL batch_execute)
                                    let mut out = Vec::new();
                                    write_pg_cmd_complete(&mut out, "OK");
                                    out.push(b'Z');
                                    out.extend_from_slice(&5i32.to_be_bytes());
                                    out.push(b'I');
                                    let _ = stream.write_all(&out).await;
                                }
                                b'P' => {
                                    // Parse: stmt_name\0 query\0 int16 ...
                                    let first_nul = payload.iter().position(|&b| b == 0).unwrap_or(0);
                                    let rest = &payload[first_nul + 1..];
                                    let q_nul = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
                                    current_sql = String::from_utf8_lossy(&rest[..q_nul]).to_string();
                                    let mut out = Vec::new();
                                    out.push(b'1'); // ParseComplete
                                    out.extend_from_slice(&4i32.to_be_bytes());
                                    let _ = stream.write_all(&out).await;
                                }
                                b'D' => {
                                    // Describe ('S' statement or 'P' portal)
                                    let mut out = Vec::new();
                                    if payload.first() == Some(&b'S') {
                                        let lower = current_sql.to_ascii_lowercase();
                                        let oids: Vec<u32> = if lower.contains("insert into control_audit_log") {
                                            vec![25, 25, 25, 25, 25, 25, 16, 25, 25, 25, 25, 25]
                                        } else if lower.contains("from control_audit_log") && lower.contains("select") {
                                            vec![20]
                                        } else {
                                            let max_p = (1..=16)
                                                .rev()
                                                .find(|i| current_sql.contains(&format!("${i}")))
                                                .unwrap_or(0);
                                            vec![25; max_p]
                                        };
                                        out.push(b't');
                                        out.extend_from_slice(&((4 + 2 + oids.len() * 4) as i32).to_be_bytes());
                                        out.extend_from_slice(&(oids.len() as i16).to_be_bytes());
                                        for oid in oids {
                                            out.extend_from_slice(&(oid as i32).to_be_bytes());
                                        }
                                    }
                                    write_pg_row_desc_for_sql(&current_sql, &mut out);
                                    let _ = stream.write_all(&out).await;
                                }
                                b'B' => {
                                    // Bind: portal\0 stmt\0 num_fmt(i16) fmts... num_params(i16) [len(i32) bytes]...
                                    bound_params = parse_pg_bind_params(&payload);
                                    let mut out = Vec::new();
                                    out.push(b'2'); // BindComplete
                                    out.extend_from_slice(&4i32.to_be_bytes());
                                    let _ = stream.write_all(&out).await;
                                }
                                b'E' => {
                                    let mut out = Vec::new();
                                    execute_pg_query(&st, &current_sql, &bound_params, &mut out);
                                    let _ = stream.write_all(&out).await;
                                }
                                b'S' => {
                                    let mut out = Vec::new();
                                    out.push(b'Z');
                                    out.extend_from_slice(&5i32.to_be_bytes());
                                    out.push(b'I');
                                    let _ = stream.write_all(&out).await;
                                }
                                _ => {}
                            }
                        }
                    });
                }
            }
        }
    });

    (addr, state, stop_tx)
}

fn write_pg_cmd_complete(out: &mut Vec<u8>, tag: &str) {
    out.push(b'C');
    out.extend_from_slice(&((4 + tag.len() + 1) as i32).to_be_bytes());
    out.extend_from_slice(tag.as_bytes());
    out.push(0);
}

fn write_pg_row_desc_for_sql(sql: &str, out: &mut Vec<u8>) {
    let norm = sql.to_ascii_lowercase();
    if norm.contains("returning") && norm.contains("control_jobs") {
        // Returning 1 column `payload_json` or full columns — let's check!
        write_text_cols_desc(
            out,
            &[
                "job_id",
                "kind",
                "status",
                "repo",
                "pr_number",
                "commit_sha",
                "payload_json",
                "worker_id",
                "created_at_utc",
                "updated_at_utc",
                "attempts",
                "last_error",
            ],
        );
    } else if norm.starts_with("select") && norm.contains("control_audit_log") {
        write_text_cols_desc(out, &["entry_json"]);
    } else if norm.starts_with("select") && norm.contains("control_jobs") {
        write_text_cols_desc(
            out,
            &[
                "job_id",
                "kind",
                "status",
                "repo",
                "pr_number",
                "commit_sha",
                "payload_json",
                "worker_id",
                "created_at_utc",
                "updated_at_utc",
                "attempts",
                "last_error",
            ],
        );
    } else {
        out.push(b'n'); // NoData
        out.extend_from_slice(&4i32.to_be_bytes());
    }
}

fn write_text_cols_desc(out: &mut Vec<u8>, cols: &[&str]) {
    let mut body = Vec::new();
    body.extend_from_slice(&(cols.len() as i16).to_be_bytes());
    for name in cols {
        body.extend_from_slice(name.as_bytes());
        body.push(0);
        body.extend_from_slice(&0i32.to_be_bytes()); // table oid
        body.extend_from_slice(&0i16.to_be_bytes()); // col attr
        body.extend_from_slice(&25i32.to_be_bytes()); // TEXT oid
        body.extend_from_slice(&(-1i16).to_be_bytes());
        body.extend_from_slice(&(-1i32).to_be_bytes());
        body.extend_from_slice(&0i16.to_be_bytes()); // text format
    }
    out.push(b'T');
    out.extend_from_slice(&((4 + body.len()) as i32).to_be_bytes());
    out.extend_from_slice(&body);
}

fn parse_pg_bind_params(payload: &[u8]) -> Vec<String> {
    let mut idx = 0;
    while idx < payload.len() && payload[idx] != 0 {
        idx += 1;
    }
    idx += 1;
    while idx < payload.len() && payload[idx] != 0 {
        idx += 1;
    }
    idx += 1;
    if idx + 2 > payload.len() {
        return Vec::new();
    }
    let n_fmt = i16::from_be_bytes([payload[idx], payload[idx + 1]]) as usize;
    idx += 2 + n_fmt * 2;
    if idx + 2 > payload.len() {
        return Vec::new();
    }
    let n_params = i16::from_be_bytes([payload[idx], payload[idx + 1]]) as usize;
    idx += 2;
    let mut out = Vec::with_capacity(n_params);
    for _ in 0..n_params {
        if idx + 4 > payload.len() {
            break;
        }
        let len = i32::from_be_bytes([
            payload[idx],
            payload[idx + 1],
            payload[idx + 2],
            payload[idx + 3],
        ]);
        idx += 4;
        if len < 0 {
            out.push(String::new());
        } else {
            let l = len as usize;
            if idx + l > payload.len() {
                break;
            }
            out.push(String::from_utf8_lossy(&payload[idx..idx + l]).into_owned());
            idx += l;
        }
    }
    out
}

fn write_data_row(out: &mut Vec<u8>, cols: &[String]) {
    let mut body = Vec::new();
    body.extend_from_slice(&(cols.len() as i16).to_be_bytes());
    for c in cols {
        body.extend_from_slice(&(c.len() as i32).to_be_bytes());
        body.extend_from_slice(c.as_bytes());
    }
    out.push(b'D');
    out.extend_from_slice(&((4 + body.len()) as i32).to_be_bytes());
    out.extend_from_slice(&body);
}

fn execute_pg_query(st: &Arc<Mutex<PgWireState>>, sql: &str, params: &[String], out: &mut Vec<u8>) {
    let norm = sql.to_ascii_lowercase();
    let mut g = st.lock().unwrap();
    if norm.starts_with("insert into control_audit_log") {
        if let Some(entry_json) = params.last() {
            g.audits.push(entry_json.clone());
        }
        write_pg_cmd_complete(out, "INSERT 0 1");
    } else if norm.starts_with("select") && norm.contains("control_audit_log") {
        for e in g.audits.iter().rev() {
            write_data_row(out, std::slice::from_ref(e));
        }
        write_pg_cmd_complete(out, "SELECT");
    } else {
        let _ = &mut g.jobs;
        write_pg_cmd_complete(out, "OK");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prod_cumulative_p1_tls13_github_app_slack_live_oidc_jwks_rotation_mcp_oauth_and_postgres()
{
    let _ = rustls::crypto::ring::default_provider().install_default();
    let temp = tempfile::tempdir().expect("tempdir");
    let repo_root = temp.path().join("p1-service");
    std::fs::create_dir_all(&repo_root).expect("mkdir");
    let bin = env!("CARGO_BIN_EXE_makefast");

    // 1. Test `makefast --no-prompt --json init` non-interactive CI ergonomics
    let init_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "init",
            "--name",
            "p1-core",
            "--mode",
            "ask",
        ])
        .output()
        .expect("makefast --no-prompt init");
    assert!(init_out.status.success());

    let engine = Arc::new(MakefastEngine::open_or_default(&repo_root).expect("open engine"));

    // 2. Generate RSA-2048 & P-256 OIDC IdP keys + GitHub App RSA-2048 key + TLS 1.3 Root CA & Leaf Cert
    let mut rng = rand::thread_rng();
    let oidc_rsa_priv = RsaPrivateKey::new(&mut rng, 2048).expect("oidc RSA key");
    let oidc_rsa_pub = RsaPublicKey::from(&oidc_rsa_priv);
    let oidc_es256_priv = P256SigningKey::random(&mut OsRng);
    let oidc_es256_pub = oidc_es256_priv.verifying_key().to_encoded_point(false);

    let gh_app_rsa_priv = RsaPrivateKey::new(&mut rng, 2048).expect("github app RSA key");
    let gh_app_pem = gh_app_rsa_priv
        .to_pkcs8_pem(rsa::pkcs8::LineEnding::LF)
        .expect("gh app pem")
        .to_string();

    let rsa_jwk = JwkKey {
        kty: "RSA".to_string(),
        kid: Some("idp-rsa-1".to_string()),
        alg: Some("RS256".to_string()),
        key_use: Some("sig".to_string()),
        crv: None,
        n: Some(URL_SAFE_NO_PAD.encode(oidc_rsa_pub.n().to_bytes_be())),
        e: Some(URL_SAFE_NO_PAD.encode(oidc_rsa_pub.e().to_bytes_be())),
        x: None,
        y: None,
    };
    let es256_jwk = JwkKey {
        kty: "EC".to_string(),
        kid: Some("idp-ec-2".to_string()),
        alg: Some("ES256".to_string()),
        key_use: Some("sig".to_string()),
        crv: Some("P-256".to_string()),
        n: None,
        e: None,
        x: Some(URL_SAFE_NO_PAD.encode(oidc_es256_pub.x().expect("x").as_slice())),
        y: Some(URL_SAFE_NO_PAD.encode(oidc_es256_pub.y().expect("y").as_slice())),
    };

    let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![
        rcgen::KeyUsagePurpose::KeyCertSign,
        rcgen::KeyUsagePurpose::CrlSign,
    ];
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let ca_pem = ca_cert.pem();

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
    let tls_addr = tls_listener.local_addr().unwrap();
    let https_origin = format!("https://localhost:{}", tls_addr.port());
    let rotated = Arc::new(AtomicBool::new(false));
    let tls13_count = Arc::new(AtomicUsize::new(0));
    let https_req_count = Arc::new(AtomicUsize::new(0));
    let slack_posts = Arc::new(AtomicUsize::new(0));
    let gh_merges = Arc::new(AtomicUsize::new(0));

    let rot_ref = Arc::clone(&rotated);
    let hs_ref = Arc::clone(&tls13_count);
    let req_ref = Arc::clone(&https_req_count);
    let slack_ref = Arc::clone(&slack_posts);
    let merge_ref = Arc::clone(&gh_merges);
    let origin_ref = https_origin.clone();

    let tls_task = tokio::spawn(async move {
        while let Ok((tcp, _)) = tls_listener.accept().await {
            let acc = acceptor.clone();
            let rot = Arc::clone(&rot_ref);
            let hs = Arc::clone(&hs_ref);
            let rq = Arc::clone(&req_ref);
            let sl = Arc::clone(&slack_ref);
            let mg = Arc::clone(&merge_ref);
            let orig = origin_ref.clone();
            let jwk1 = rsa_jwk.clone();
            let jwk2 = es256_jwk.clone();
            tokio::spawn(async move {
                let Ok(tls_stream) = acc.accept(tcp).await else {
                    return;
                };
                assert_eq!(
                    tls_stream.get_ref().1.protocol_version(),
                    Some(rustls::ProtocolVersion::TLSv1_3)
                );
                hs.fetch_add(1, Ordering::Relaxed);
                let io = TokioIo::new(tls_stream);
                let svc = service_fn(move |req: Request<Incoming>| {
                    let rot = Arc::clone(&rot);
                    let rq = Arc::clone(&rq);
                    let sl = Arc::clone(&sl);
                    let mg = Arc::clone(&mg);
                    let orig = orig.clone();
                    let jwk1 = jwk1.clone();
                    let jwk2 = jwk2.clone();
                    async move {
                        rq.fetch_add(1, Ordering::Relaxed);
                        let method = req.method().clone();
                        let path = req.uri().path().to_string();
                        let auth = req
                            .headers()
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        let _ = req.into_body().collect().await;

                        let (code, body) = match (method, path.as_str()) {
                            (Method::GET, "/.well-known/openid-configuration") => (
                                StatusCode::OK,
                                json!({
                                    "issuer": orig,
                                    "jwks_uri": format!("{orig}/jwks.json")
                                }),
                            ),
                            (Method::GET, "/jwks.json") => {
                                let set = if rot.load(Ordering::Relaxed) {
                                    JwkSet {
                                        keys: vec![jwk1, jwk2],
                                    }
                                } else {
                                    JwkSet { keys: vec![jwk1] }
                                };
                                (StatusCode::OK, serde_json::to_value(set).unwrap())
                            }
                            (Method::POST, "/app/installations/99/access_tokens") => {
                                assert!(auth.starts_with("Bearer eyJ"));
                                (
                                    StatusCode::CREATED,
                                    json!({
                                        "token": "ghs_p1_tls13_live_token",
                                        "expires_at": "2099-01-01T00:00:00Z"
                                    }),
                                )
                            }
                            (Method::GET, p) if p.contains("/comments") => {
                                assert_eq!(auth, "Bearer ghs_p1_tls13_live_token");
                                (StatusCode::OK, json!([]))
                            }
                            (Method::POST, p) if p.contains("/comments") => (
                                StatusCode::CREATED,
                                json!({ "id": 8011, "html_url": "https://github.com/acme/p1/issues/801#issuecomment-8011" }),
                            ),
                            (Method::POST, p) if p.contains("/check-runs") => {
                                (StatusCode::CREATED, json!({ "id": 8012 }))
                            }
                            (Method::PUT, p) if p.ends_with("/merge") => {
                                mg.fetch_add(1, Ordering::Relaxed);
                                (StatusCode::OK, json!({ "merged": true }))
                            }
                            (Method::POST, "/slack/webhook") => {
                                sl.fetch_add(1, Ordering::Relaxed);
                                (StatusCode::OK, json!({ "ok": true }))
                            }
                            _ => (StatusCode::NOT_FOUND, json!({ "error": "not found" })),
                        };

                        Ok::<_, Infallible>(
                            Response::builder()
                                .status(code)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(body.to_string())))
                                .unwrap(),
                        )
                    }
                });
                let _ = http1::Builder::new().serve_connection(io, svc).await;
            });
        }
    });

    // 3. Exchange GitHub App RS256 JWT for installation token over real TLS 1.3 & post Slack HTTPS blocks
    let app_creds = GitHubAppCredentials::new("98765", &gh_app_pem, &https_origin)
        .expect("GitHubAppCredentials")
        .with_root_certificate_pem(ca_pem.as_bytes())
        .expect("attach CA PEM");
    let gh_adapter = app_creds
        .exchange_installation_token(99)
        .await
        .expect("exchange GitHub App RS256 JWT over TLS 1.3");

    let tls_client = build_forge_http_client(Some(ca_pem.as_bytes())).expect("build TLS client");
    post_slack_webhook_with_client(
        &tls_client,
        &format!("{https_origin}/slack/webhook"),
        &build_slack_pr_approval_blocks(
            "acme/p1",
            801,
            "801801abcdef8018",
            mf_protocol::RiskLevel::Low,
            "TLS 1.3 + OIDC JWKS upgrade",
            "https://github.com/acme/p1/pull/801",
        ),
    )
    .await
    .expect("post Slack webhook over TLS 1.3");
    assert_eq!(slack_posts.load(Ordering::Relaxed), 1);

    // 4. Boot ControlPlaneServer with live `OidcJwksVerifier` (TLS 1.3) + `PostgresControlStore` (audit) + VPC Worker
    let (pg_addr, _pg_state, pg_stop) = spawn_pg_wire_server().await;
    let pg_store = Arc::new(
        PostgresControlStore::connect_notls(&format!(
            "postgres://makefast@127.0.0.1:{}/makefast",
            pg_addr.port()
        ))
        .await
        .expect("connect tokio_postgres over PG v3 wire protocol"),
    );
    pg_store.ensure_schema().await.expect("ensure PG schema");
    let pg_audit = pg_store
        .record_signed_action(
            engine.signer(),
            mf_control::AuditSurface::ControlPlane,
            "pg-operator@acme.io",
            "db.migration.verified",
            "control_audit_log",
            true,
            &json!({"driver": "tokio-postgres"}),
        )
        .await
        .expect("record signed action in Postgres");
    let pg_audits = pg_store
        .list_audit_entries(10)
        .await
        .expect("list PG audits");
    assert_eq!(pg_audits.len(), 1);
    assert!(verify_action_audit_entry(&pg_audit, &engine.public_key_hex()).unwrap());

    let jwks_verifier = Arc::new(
        OidcJwksVerifier::new(&https_origin, "makefast-prod-cp")
            .expect("OidcJwksVerifier")
            .with_min_refresh_interval(Duration::from_millis(1))
            .with_root_certificate_pem(ca_pem.as_bytes())
            .expect("JWKS root cert"),
    );

    let cp_srv = Arc::new(
        ControlPlaneServer::new(
            Arc::clone(engine.job_queue()),
            engine.store_arc(),
            Arc::new(engine.cluster_job_signer()),
            ControlPlaneConfig {
                webhook_secret: Some(b"p1-wh-secret".to_vec()),
                agent_bearer_token: Some("p1-vpc-token".to_string()),
            },
        )
        .with_jwks_verifier(Arc::clone(&jwks_verifier))
        .with_audit_store(Arc::clone(engine.audit_store()), engine.signer().clone()),
    );
    let cp_handle = Arc::clone(&cp_srv)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();

    // Enqueue webhook job -> outbound VPC worker claims & completes
    let wh_payload = serde_json::to_vec(&json!({
        "action": "opened",
        "number": 801,
        "repository": { "full_name": "acme/p1" },
        "pull_request": {
            "number": 801,
            "head": { "sha": "801801abcdef8018", "ref": "feat/p1-tls" },
            "base": { "sha": "ba5e80100001", "ref": "main" },
            "user": { "login": "p1-bot" }
        }
    }))
    .unwrap();
    let wh_sig = compute_github_signature(b"p1-wh-secret", &wh_payload);
    let (wh_status, _) = http_req(
        cp_handle.local_addr(),
        "POST",
        "/webhooks/github",
        &[
            ("X-GitHub-Event", "pull_request"),
            ("X-GitHub-Delivery", "deliv-p1-801"),
            ("X-Hub-Signature-256", &wh_sig),
            ("Content-Type", "application/json"),
        ],
        &wh_payload,
    )
    .await;
    assert_eq!(wh_status, 202);

    let worker = ClusterAgentWorker::new(
        WorkerConfig {
            worker_id: "p1-vpc-worker".to_string(),
            control_plane_origin: format!("http://{}", cp_handle.local_addr()),
            agent_bearer_token: "p1-vpc-token".to_string(),
            pinned_control_plane_pubkey_hex: cp_srv.public_key_hex(),
            work_root: temp.path().join("p1-worker"),
            makefast_config: engine.config().clone(),
        },
        engine.signer().clone(),
        engine.store_arc(),
    )
    .unwrap();
    let w_out = worker.poll_and_execute_once().await.unwrap().unwrap();
    assert!(w_out.envelope_verified && w_out.succeeded);

    // 5. Verify Hosted MCP RFC 9728 `/.well-known/oauth-protected-resource` + OAuth JWT Bearer validator!
    let mcp_jwks = Arc::clone(&jwks_verifier);
    let rt_handle = tokio::runtime::Handle::current();
    let mcp_srv = Arc::new(
        McpServer::new(Arc::clone(&engine))
            .with_platform_extensions(Arc::clone(&engine) as Arc<dyn MakefastPlatformExtensions>)
            .with_oauth_resource_metadata(&https_origin, "https://mcp.acme.internal/mcp")
            .with_bearer_validator(Arc::new(move |tok: &str| {
                let v = Arc::clone(&mcp_jwks);
                let owned = tok.to_string();
                tokio::task::block_in_place(|| rt_handle.block_on(v.verify_bearer_token(&owned)))
                    .is_ok()
            })),
    );
    let mcp_handle = mcp_srv
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();

    let (prm_code, prm_body) = http_req(
        mcp_handle.local_addr(),
        "GET",
        "/.well-known/oauth-protected-resource",
        &[],
        &[],
    )
    .await;
    assert_eq!(prm_code, 200);
    let prm: OAuthProtectedResourceMetadata = serde_json::from_str(&prm_body).unwrap();
    assert_eq!(prm.authorization_servers, vec![https_origin.clone()]);

    // 6. Mint `RS256` OIDC JWT -> call MCP & `/api/v1/audit`, then rotate IdP to `ES256` (`idp-ec-2`) -> auto-refreshes JWKS over TLS 1.3!
    let now_ts = Utc::now().timestamp();
    let claims = OidcTokenClaims {
        iss: https_origin.clone(),
        sub: "staff-sre@acme.io".to_string(),
        aud: json!("makefast-prod-cp"),
        exp: now_ts + 600,
        iat: Some(now_ts),
        nbf: Some(now_ts - 5),
        email: Some("staff-sre@acme.io".to_string()),
        roles: vec!["platform_admin".to_string()],
    };
    let rs256_jwt =
        mint_rs256_oidc_jwt(&oidc_rsa_priv, Some("idp-rsa-1"), &claims).expect("mint RS256 JWT");

    let (mcp_ok, mcp_resp) = http_req(
        mcp_handle.local_addr(),
        "POST",
        "/mcp",
        &[
            ("Authorization", &format!("Bearer {rs256_jwt}")),
            ("Content-Type", "application/json"),
        ],
        &serde_json::to_vec(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})).unwrap(),
    )
    .await;
    assert_eq!(mcp_ok, 200);
    let mcp_val: Value = serde_json::from_str(&mcp_resp).unwrap();
    assert_eq!(mcp_val["result"]["tools"].as_array().unwrap().len(), 18);

    // Rotate IdP to publish `idp-ec-2` (`ES256`) and verify `ControlPlaneServer` `/api/v1/audit` auto-refreshes JWKS!
    rotated.store(true, Ordering::Relaxed);
    tokio::time::sleep(Duration::from_millis(5)).await;
    let es256_jwt =
        mint_es256_oidc_jwt(&oidc_es256_priv, Some("idp-ec-2"), &claims).expect("mint ES256 JWT");
    let (aud_code, aud_body) = http_req(
        cp_handle.local_addr(),
        "GET",
        "/api/v1/audit",
        &[("Authorization", &format!("Bearer {es256_jwt}"))],
        &[],
    )
    .await;
    assert_eq!(aud_code, 200, "ES256 JWKS rotation failed: {aud_body}");
    let aud_resp: AuditListResponse = serde_json::from_str(&aud_body).unwrap();
    assert_eq!(
        aud_resp.principal.as_ref().map(|p| p.subject.as_str()),
        Some("staff-sre@acme.io")
    );
    assert!(!aud_resp.entries.is_empty());

    // 7. Record PR #801 approval, run Gate + Council, and upsert proof + squash-merge over TLS 1.3 GitHub REST!
    engine
        .store()
        .record_pr_approval(&PrApprovalRecord {
            repo: "acme/p1".to_string(),
            pr_number: 801,
            commit_sha: "801801abcdef8018".to_string(),
            actor_handle: "@staff-sre".to_string(),
            approved: true,
            source: "github".to_string(),
            recorded_at_utc: "2026-11-29T16:00:00Z".to_string(),
        })
        .unwrap();
    let bundle = ProofBundleInput {
        repo: "acme/p1".to_string(),
        pr_number: Some(801),
        base_commit: "ba5e80100001".to_string(),
        candidate_commit: "801801abcdef8018".to_string(),
        change_category: Some("security".to_string()),
        environment: Some("production".to_string()),
        triggering_actor: "p1-bot".to_string(),
        approving_actor: None,
        tri_fork: None,
        browser: None,
        iac: None,
        sql_lint: Some(SqlMigrationLintReport {
            files_checked: 1,
            statements_checked: 2,
            findings: Vec::new(),
            risk_floor: RiskLevel::Low,
            passed: true,
        }),
        external_signals: vec![mf_protocol::ExternalCheckSignal {
            source: "p1-integration-checks".to_string(),
            passed: true,
            raised_risk: None,
            summary: "TLS 1.3 forge, OIDC JWKS, and Postgres checks passed".to_string(),
        }],
    };
    let (dec, _rcpt, council, _chg, comment_md) = engine
        .prove_evaluate_with_council(
            bundle.clone(),
            None,
            "Enable TLS 1.3 Forge, live OIDC JWKS, and PostgreSQL control store",
            "Replace prototype HTTP/JWT stand-ins with production implementations",
        )
        .unwrap();
    assert!(council.passed);
    assert_eq!(dec.action, GateAction::AutoMergeAllowed);
    assert!(comment_md.starts_with(PROOF_COMMENT_MARKER));

    gh_adapter
        .upsert_pr_proof_comment("acme/p1", 801, &comment_md)
        .await
        .expect("TLS 1.3 GitHub comment upsert");
    gh_adapter
        .publish_check_run("acme/p1", &bundle, &dec, &comment_md)
        .await
        .expect("TLS 1.3 GitHub check run");
    assert!(gh_adapter
        .merge_pull_request_if_allowed("acme/p1", 801, "feat(p1): TLS 1.3 & JWKS (#801)", &dec)
        .await
        .expect("TLS 1.3 GitHub merge"));
    assert_eq!(gh_merges.load(Ordering::Relaxed), 1);
    assert!(tls13_count.load(Ordering::Relaxed) >= 3);
    assert!(https_req_count.load(Ordering::Relaxed) >= 8);

    cp_handle.shutdown().await;
    mcp_handle.shutdown().await;
    let _ = pg_stop.send(());
    tls_task.abort();
}
