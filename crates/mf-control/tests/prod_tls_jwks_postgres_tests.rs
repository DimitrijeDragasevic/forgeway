//! Production Wave 1 (`P1`) end-to-end integration suite for `mf-control` & `mf-forge-mcp`:
//! 1. Real TLS 1.3 (`tokio-rustls` + `rcgen`) HTTPS server acting as:
//!    - OpenID Connect Identity Provider (`/.well-known/openid-configuration` + `/jwks.json`)
//!      with live key rotation from `key-1` (`RS256`) + `key-eddsa` (`EdDSA`) to `key-2` (`ES256`),
//!    - GitHub App API (`/app/installations/42/access_tokens` verifying `RS256` App JWT +
//!      `/repos/acme/checkout/issues/7/comments` with transient `503` retry & token redaction),
//!    - Slack HTTPS incoming webhook (`/services/T111/B222/...` with secret redaction).
//! 2. `ControlPlaneServer` `/api/v1/audit` secured by live `OidcJwksVerifier` over TLS 1.3
//!    (validating `RS256`, `EdDSA`, rotated `ES256`, rate-limiting unknown-`kid` floods, and
//!    rejecting expired, wrong-aud, wrong-iss, `alg:none`, and `kty`/`alg`-confused tokens).
//! 3. Real PostgreSQL v3 binary wire-protocol server over `TcpListener` (`StartupMessage`,
//!    `AuthenticationOk`, `ParameterStatus`, `ReadyForQuery`, `SimpleQuery`, and full Extended
//!    Query `Parse`/`Bind`/`Describe`/`Execute`/`Sync`) exercising `PostgresControlStore` and
//!    Postgres-backed `ControlPlaneServer` end-to-end (`ensure_schema`, `enqueue_job` idempotency,
//!    `claim_next_job` with `FOR UPDATE SKIP LOCKED`, `complete_job`, and `record_signed_action`).
//! 4. Hosted MCP OAuth 2.0 Protected Resource Metadata (`GET /.well-known/oauth-protected-resource`)
//!    and `.with_bearer_validator(...)` alongside static CI tokens.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use bytes::Bytes;
use chrono::Utc;
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::client::legacy::Client as HyperClient;
use hyper_util::rt::{TokioExecutor, TokioIo};
use mf_control::{
    compute_github_signature, mint_eddsa_oidc_jwt, mint_es256_oidc_jwt, mint_hs256_oidc_jwt,
    mint_rs256_oidc_jwt, verify_action_audit_entry, verify_job_envelope, verify_jwt_with_jwks,
    ActionAuditStore, AuditListResponse, AuditSurface, ClaimJobRequest, ClusterJobSigner,
    CompleteJobRequest, CompleteJobResponse, ControlPlaneConfig, ControlPlaneServer, JobQueue,
    JobsListResponse, JwkKey, JwkSet, OidcJwksVerifier, OidcTokenClaims, PostgresControlStore,
    SignedJobEnvelope,
};
use mf_forge_mcp::{
    build_forge_http_client, build_slack_pr_approval_blocks, post_slack_webhook_with_client,
    render_pr_proof_comment, GitHubAppCredentials, GitHubRestAdapter, GitLabRestAdapter, McpServer,
    OAuthProtectedResourceMetadata, PrApprovalRecord, StateStore, MCP_PROTOCOL_VERSION,
};
use mf_gate::{sign_receipt, ReceiptSigner};
use mf_protocol::{
    ApprovalMode, ControlJob, ForkHandle, ForkSpec, GateAction, GateDecision, IacBlastRadiusReport,
    JobKind, JobStatus, MakefastOperations, ProofBundleInput, ProtocolError, ResourceActionCounts,
    RiskLevel, SignedAuditReceipt, StorageBackendKind,
};
use p256::ecdsa::SigningKey as P256SigningKey;
use p256::elliptic_curve::rand_core::OsRng;
use rsa::pkcs1::{EncodeRsaPrivateKey, LineEnding};
use rsa::pkcs8::EncodePrivateKey;
use rsa::{RsaPrivateKey, RsaPublicKey};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio_rustls::TlsAcceptor;

// ===========================================================================
// Helper 1: Real TLS 1.3 (`tokio-rustls` + `rcgen`) HTTPS Test Server
// ===========================================================================

struct Tls13ServerHandle {
    addr: SocketAddr,
    ca_pem: String,
    tls13_handshakes: Arc<AtomicUsize>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl Tls13ServerHandle {
    fn https_base_url(&self) -> String {
        format!("https://localhost:{}", self.addr.port())
    }
}

impl Drop for Tls13ServerHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

async fn spawn_tls13_https_server<F>(handler: F) -> Tls13ServerHandle
where
    F: Fn(Method, String, Vec<(String, String)>, Bytes) -> (StatusCode, Value)
        + Send
        + Sync
        + 'static,
{
    let _ = rustls::crypto::ring::default_provider().install_default();

    // Generate X.509v3 Root CA + signed ServerAuth leaf certificate with SANs `localhost` & `127.0.0.1`
    let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).expect("ca params");
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![
        rcgen::KeyUsagePurpose::KeyCertSign,
        rcgen::KeyUsagePurpose::CrlSign,
    ];
    let ca_key = rcgen::KeyPair::generate().expect("generate CA keypair");
    let ca_cert = ca_params.self_signed(&ca_key).expect("self-sign CA cert");
    let ca_pem = ca_cert.pem();

    let mut leaf_params =
        rcgen::CertificateParams::new(vec!["localhost".to_string(), "127.0.0.1".to_string()])
            .expect("leaf params");
    leaf_params.is_ca = rcgen::IsCa::NoCa;
    leaf_params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    let leaf_key = rcgen::KeyPair::generate().expect("generate leaf keypair");
    let leaf_cert = leaf_params
        .signed_by(&leaf_key, &ca_cert, &ca_key)
        .expect("sign leaf cert with CA");

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut server_cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("strictly pin TLS 1.3")
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf_cert.der().clone(), ca_cert.der().clone()],
            rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(
                leaf_key.serialize_der(),
            )),
        )
        .expect("server cert chain");
    server_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];

    let acceptor = TlsAcceptor::from(Arc::new(server_cfg));
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind TLS listener");
    let addr = listener.local_addr().expect("local_addr");
    let tls13_handshakes = Arc::new(AtomicUsize::new(0));
    let hs_counter = Arc::clone(&tls13_handshakes);
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                accepted = listener.accept() => {
                    let Ok((tcp, _)) = accepted else { continue; };
                    let _ = tcp.set_nodelay(true);
                    let acceptor = acceptor.clone();
                    let handler = Arc::clone(&handler);
                    let hs_counter = Arc::clone(&hs_counter);

                    tokio::spawn(async move {
                        let Ok(tls_stream) = acceptor.accept(tcp).await else {
                            return;
                        };
                        assert_eq!(
                            tls_stream.get_ref().1.protocol_version(),
                            Some(rustls::ProtocolVersion::TLSv1_3),
                            "connection must negotiate TLS 1.3"
                        );
                        hs_counter.fetch_add(1, Ordering::Relaxed);

                        let io = TokioIo::new(tls_stream);
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let handler = Arc::clone(&handler);
                            async move {
                                let method = req.method().clone();
                                let pq = req
                                    .uri()
                                    .path_and_query()
                                    .map(|p| p.as_str().to_string())
                                    .unwrap_or_else(|| req.uri().path().to_string());
                                let headers: Vec<(String, String)> = req
                                    .headers()
                                    .iter()
                                    .map(|(k, v)| {
                                        (
                                            k.as_str().to_ascii_lowercase(),
                                            v.to_str().unwrap_or("").to_string(),
                                        )
                                    })
                                    .collect();
                                let body = req
                                    .into_body()
                                    .collect()
                                    .await
                                    .map(|c| c.to_bytes())
                                    .unwrap_or_default();
                                let (status, resp_val) = handler(method, pq, headers, body);
                                let resp = Response::builder()
                                    .status(status)
                                    .header(header::CONTENT_TYPE, "application/json")
                                    .body(Full::new(Bytes::from(resp_val.to_string())))
                                    .unwrap();
                                Ok::<_, Infallible>(resp)
                            }
                        });
                        let _ = http1::Builder::new().serve_connection(io, svc).await;
                    });
                }
            }
        }
    });

    Tls13ServerHandle {
        addr,
        ca_pem,
        tls13_handshakes,
        shutdown_tx: Some(shutdown_tx),
    }
}

// ===========================================================================
// Test 1: TLS 1.3 OIDC Discovery + JWKS Rotation (`RS256` -> `ES256` + `EdDSA`)
//         + GitHub App `RS256` JWT Installation Exchange + Retry & Redaction
// ===========================================================================

#[derive(Default)]
struct IdpAndForgeMockState {
    issuer_url: String,
    active_jwks: JwkSet,
    discovery_fetches: usize,
    jwks_fetches: usize,
    gh_comments: Vec<(u64, String)>,
    gh_list_attempts: usize,
    gitlab_notes: Vec<(u64, String)>,
    slack_deliveries: Vec<Value>,
}

#[tokio::test]
async fn tls13_oidc_jwks_key_rotation_github_app_exchange_and_secret_redaction() {
    // 1. Generate real RS256 (2048-bit), ES256 (P-256), EdDSA (Ed25519), and GitHub App RSA keys
    let idp_rsa_priv = RsaPrivateKey::new(&mut OsRng, 2048).expect("generate IdP 2048-bit RSA");
    let idp_rsa_pub = RsaPublicKey::from(&idp_rsa_priv);
    let jwk_rs256 = JwkKey::from_rsa_public_key(Some("key-1-rs256".to_string()), &idp_rsa_pub);

    let idp_p256_sign = P256SigningKey::from_bytes(&[0x37u8; 32].into()).expect("P-256 scalar");
    let idp_p256_verify = *idp_p256_sign.verifying_key();
    let jwk_es256 =
        JwkKey::from_p256_verifying_key(Some("key-2-es256".to_string()), &idp_p256_verify);

    let idp_eddsa_signer = ReceiptSigner::from_seed_bytes([0x5Au8; 32]);
    let eddsa_pk_vec = hex::decode(idp_eddsa_signer.public_key_hex()).unwrap();
    let eddsa_pk_arr: [u8; 32] = eddsa_pk_vec.try_into().unwrap();
    let jwk_eddsa =
        JwkKey::from_ed25519_public_key_bytes(Some(idp_eddsa_signer.key_id()), &eddsa_pk_arr);

    let gh_app_rsa_priv =
        RsaPrivateKey::new(&mut OsRng, 2048).expect("generate GitHub App 2048-bit RSA");
    let gh_app_rsa_pub = RsaPublicKey::from(&gh_app_rsa_priv);
    let gh_app_pkcs1_pem = gh_app_rsa_priv
        .to_pkcs1_pem(LineEnding::LF)
        .expect("PKCS#1 PEM")
        .to_string();
    let gh_app_pkcs8_pem = gh_app_rsa_priv
        .to_pkcs8_pem(LineEnding::LF)
        .expect("PKCS#8 PEM")
        .to_string();

    let state = Arc::new(Mutex::new(IdpAndForgeMockState {
        issuer_url: String::new(),
        active_jwks: JwkSet {
            keys: vec![jwk_rs256.clone(), jwk_eddsa.clone()],
        },
        gh_comments: vec![(10, "Human reviewer comment".to_string())],
        ..Default::default()
    }));

    let inst_secret_token = "ghs_live_tls13_installation_secret_token_999";

    let state_srv = Arc::clone(&state);
    let https_srv = spawn_tls13_https_server(move |method, pq, headers, body| {
        let auth_hdr = headers
            .iter()
            .find(|(k, _)| k == "authorization")
            .map(|(_, v)| v.as_str())
            .unwrap_or("");

        let mut st = state_srv.lock().unwrap();
        match (method.as_str(), pq.as_str()) {
            // --- OIDC Discovery & JWKS ---
            ("GET", "/.well-known/openid-configuration") => {
                st.discovery_fetches += 1;
                let iss = st.issuer_url.clone();
                (
                    StatusCode::OK,
                    json!({
                        "issuer": iss,
                        "jwks_uri": format!("{iss}/jwks.json"),
                        "id_token_signing_alg_values_supported": ["RS256", "ES256", "EdDSA"]
                    }),
                )
            }
            ("GET", "/jwks.json") => {
                st.jwks_fetches += 1;
                (
                    StatusCode::OK,
                    serde_json::to_value(&st.active_jwks).unwrap(),
                )
            }
            // --- GitHub App Installation Token Exchange ---
            ("POST", "/app/installations/42/access_tokens") => {
                let Some(app_jwt) = auth_hdr.strip_prefix("Bearer ").map(str::trim) else {
                    return (
                        StatusCode::UNAUTHORIZED,
                        json!({"message": "missing app jwt"}),
                    );
                };
                // Verify RS256 App JWT (`iss == "998877"`, valid signature & exp)
                // Re-encode payload with `sub` + `aud` check or verify RS256 directly via JWKS:
                let segs: Vec<&str> = app_jwt.split('.').collect();
                assert_eq!(segs.len(), 3);
                let claims_json: Value =
                    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(segs[1]).unwrap()).unwrap();
                assert_eq!(claims_json["iss"], "998877");
                let iat = claims_json["iat"].as_i64().unwrap();
                let exp = claims_json["exp"].as_i64().unwrap();
                assert_eq!(
                    exp - iat,
                    600,
                    "iat = now - 60, exp = now + 540 => 600s window"
                );

                // Cryptographically verify RS256 signature against gh_app_rsa_pub
                use rsa::pkcs1v15::{Signature as RsaSig, VerifyingKey as RsaVk};
                use rsa::signature::Verifier;
                let vk = RsaVk::<sha2::Sha256>::new(gh_app_rsa_pub.clone());
                let sig_raw = URL_SAFE_NO_PAD.decode(segs[2]).unwrap();
                let sig = RsaSig::try_from(sig_raw.as_slice()).expect("valid RS256 sig");
                vk.verify(format!("{}.{}", segs[0], segs[1]).as_bytes(), &sig)
                    .expect("GitHub App RS256 JWT signature must verify");

                (
                    StatusCode::CREATED,
                    json!({
                        "token": inst_secret_token,
                        "expires_at": "2026-12-31T00:00:00Z"
                    }),
                )
            }
            // --- GitHub Comments with transient 503 retry + token redaction probe ---
            ("GET", "/repos/acme/checkout/issues/7/comments") => {
                if auth_hdr != format!("Bearer {inst_secret_token}") {
                    return (
                        StatusCode::UNAUTHORIZED,
                        json!({"message": format!("bad credentials: {auth_hdr}")}),
                    );
                }
                st.gh_list_attempts += 1;
                if st.gh_list_attempts == 1 {
                    // First attempt returns 503 Service Unavailable to verify idempotent retry!
                    return (
                        StatusCode::SERVICE_UNAVAILABLE,
                        json!({"message": "upstream overloaded"}),
                    );
                }
                let list: Vec<Value> = st
                    .gh_comments
                    .iter()
                    .map(|(id, b)| json!({ "id": id, "body": b }))
                    .collect();
                (StatusCode::OK, Value::Array(list))
            }
            ("POST", "/repos/acme/checkout/issues/7/comments") => {
                if auth_hdr != format!("Bearer {inst_secret_token}") {
                    return (StatusCode::UNAUTHORIZED, json!({"message": "unauthorized"}));
                }
                let payload: Value = serde_json::from_slice(&body).unwrap();
                let b = payload["body"].as_str().unwrap().to_string();
                st.gh_comments.push((501, b.clone()));
                (
                    StatusCode::CREATED,
                    json!({
                        "id": 501,
                        "body": b,
                        "html_url": "https://github.internal/acme/checkout/pull/7#issuecomment-501"
                    }),
                )
            }
            ("PATCH", "/repos/acme/checkout/issues/comments/501") => {
                let payload: Value = serde_json::from_slice(&body).unwrap();
                let b = payload["body"].as_str().unwrap().to_string();
                for (id, existing) in &mut st.gh_comments {
                    if *id == 501 {
                        *existing = b.clone();
                    }
                }
                (StatusCode::OK, json!({ "id": 501, "body": b }))
            }
            // Endpoint deliberately echoing the caller's token in a 403 error to test redaction!
            ("GET", "/repos/acme/forbidden/issues/1/comments") => (
                StatusCode::FORBIDDEN,
                json!({ "message": format!("token rejected: {auth_hdr}") }),
            ),
            // --- GitLab over TLS 1.3 ---
            ("GET", "/api/v4/projects/acme%2Fcheckout/merge_requests/9/notes") => {
                let notes: Vec<Value> = st
                    .gitlab_notes
                    .iter()
                    .map(|(id, b)| json!({ "id": id, "body": b }))
                    .collect();
                (StatusCode::OK, Value::Array(notes))
            }
            ("POST", "/api/v4/projects/acme%2Fcheckout/merge_requests/9/notes") => {
                let payload: Value = serde_json::from_slice(&body).unwrap();
                let b = payload["body"].as_str().unwrap().to_string();
                st.gitlab_notes.push((901, b.clone()));
                (StatusCode::CREATED, json!({ "id": 901, "body": b }))
            }
            // --- Slack over TLS 1.3 ---
            ("POST", "/services/T111/B222/SLACK_SECRET_WEBHOOK_777") => {
                let payload: Value = serde_json::from_slice(&body).unwrap();
                st.slack_deliveries.push(payload);
                (StatusCode::OK, json!({ "ok": true }))
            }
            ("POST", "/services/T111/B222/SLACK_SECRET_FAIL_888") => (
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({ "error": "webhook failed for SLACK_SECRET_FAIL_888" }),
            ),
            _ => (
                StatusCode::NOT_FOUND,
                json!({ "error": format!("unknown route {} {}", method, pq) }),
            ),
        }
    })
    .await;

    let https_origin = https_srv.https_base_url();
    state.lock().unwrap().issuer_url = https_origin.clone();

    // -----------------------------------------------------------------------
    // Part A: GitHub App PKCS#1 & PKCS#8 JWT Minting + TLS 1.3 Token Exchange
    // -----------------------------------------------------------------------
    let app_creds_pkcs1 = GitHubAppCredentials::new("998877", &gh_app_pkcs1_pem, &https_origin)
        .expect("PKCS#1 GitHubAppCredentials")
        .with_root_certificate_pem(https_srv.ca_pem.as_bytes())
        .expect("attach custom CA")
        .with_user_agent("makefast-prod-p1/1.0")
        .expect("user agent");
    assert!(format!("{app_creds_pkcs1:?}").contains("[REDACTED]"));
    assert!(!format!("{app_creds_pkcs1:?}").contains("PRIVATE KEY"));

    // Verify PKCS#8 PEM also parses and mints valid RS256 App JWTs
    let app_creds_pkcs8 = GitHubAppCredentials::new("998877", &gh_app_pkcs8_pem, &https_origin)
        .expect("PKCS#8 GitHubAppCredentials");
    let sample_app_jwt = app_creds_pkcs8.mint_app_jwt(1_700_000_000).unwrap();
    assert_eq!(sample_app_jwt.split('.').count(), 3);

    // Exchange installation token over TLS 1.3 & upsert PR proof comment (exercising 503 retry!)
    let gh_adapter: GitHubRestAdapter = app_creds_pkcs1
        .exchange_installation_token(42)
        .await
        .expect("exchange installation token over TLS 1.3");
    assert!(format!("{gh_adapter:?}").contains("[REDACTED]"));

    let sample_bundle = ProofBundleInput {
        repo: "acme/checkout".to_string(),
        pr_number: Some(7),
        base_commit: "aaa111".to_string(),
        candidate_commit: "bbb222".to_string(),
        change_category: None,
        environment: Some("production".to_string()),
        triggering_actor: "makefast-bot".to_string(),
        approving_actor: Some("staff-sre".to_string()),
        tri_fork: None,
        browser: None,
        iac: None,
        sql_lint: None,
        external_signals: Vec::new(),
    };
    let sample_decision = GateDecision {
        effective_mode: ApprovalMode::Ask,
        computed_risk: RiskLevel::Low,
        checks_passed: true,
        distinct_approver_satisfied: true,
        action: GateAction::AutoMergeAllowed,
        reasons: vec!["all checks green".to_string()],
    };
    let proof_md = render_pr_proof_comment(&sample_bundle, &sample_decision, None);

    let c1 = gh_adapter
        .upsert_pr_proof_comment("acme/checkout", 7, &proof_md)
        .await
        .expect("create comment over TLS 1.3 after 503 retry");
    assert!(c1.created);
    assert_eq!(c1.comment_id, 501);
    assert_eq!(
        state.lock().unwrap().gh_list_attempts,
        2,
        "must have retried initial 503 on GET comments"
    );

    let c2 = gh_adapter
        .upsert_pr_proof_comment("acme/checkout", 7, &format!("{proof_md}\nupdated"))
        .await
        .expect("update comment in place over TLS 1.3");
    assert!(c2.updated());
    assert_eq!(c2.comment_id, 501);

    // Verify strict token redaction when server echoes secret token in 403 error body!
    let forbidden_err = gh_adapter
        .upsert_pr_proof_comment("acme/forbidden", 1, &proof_md)
        .await
        .expect_err("403 forbidden expected");
    let err_msg = forbidden_err.to_string();
    assert!(
        !err_msg.contains(inst_secret_token),
        "installation token leaked in error: {err_msg}"
    );
    assert!(err_msg.contains("[REDACTED]"));

    // Verify GitLabRestAdapter & Slack webhook over TLS 1.3 + Slack secret redaction
    let gl_adapter = GitLabRestAdapter::new(&https_origin, "glpat-tls13-secret-tok")
        .expect("GitLab adapter")
        .with_root_certificate_pem(https_srv.ca_pem.as_bytes())
        .expect("GitLab custom CA");
    let gl_note = gl_adapter
        .upsert_pr_proof_comment("acme/checkout", 9, &proof_md)
        .await
        .expect("GitLab note upsert over TLS 1.3");
    assert!(gl_note.created);
    assert_eq!(gl_note.comment_id, 901);

    let tls_slack_client =
        build_forge_http_client(Some(https_srv.ca_pem.as_bytes())).expect("TLS Slack client");
    let slack_blocks = build_slack_pr_approval_blocks(
        "acme/checkout",
        7,
        "bbb222",
        RiskLevel::Low,
        "TLS 1.3 verified",
        "https://github.internal/acme/checkout/pull/7",
    );
    post_slack_webhook_with_client(
        &tls_slack_client,
        &format!("{https_origin}/services/T111/B222/SLACK_SECRET_WEBHOOK_777"),
        &slack_blocks,
    )
    .await
    .expect("Slack webhook over TLS 1.3");
    assert_eq!(state.lock().unwrap().slack_deliveries.len(), 1);

    let slack_err = post_slack_webhook_with_client(
        &tls_slack_client,
        &format!("{https_origin}/services/T111/B222/SLACK_SECRET_FAIL_888"),
        &slack_blocks,
    )
    .await
    .expect_err("500 Slack error expected");
    assert!(
        !slack_err.to_string().contains("SLACK_SECRET_FAIL_888"),
        "Slack webhook secret must be redacted: {slack_err}"
    );

    // -----------------------------------------------------------------------
    // Part B: Live `OidcJwksVerifier` over TLS 1.3 on `ControlPlaneServer`
    //         (`RS256` -> `EdDSA` -> Key Rotation to `ES256` + Negative Tests)
    // -----------------------------------------------------------------------
    let jwks_verifier = Arc::new(
        OidcJwksVerifier::new(&https_origin, "makefast-prod-api")
            .expect("construct OidcJwksVerifier")
            .with_cache_ttl(Duration::from_secs(60))
            .with_min_refresh_interval(Duration::from_millis(40))
            .with_root_certificate_pem(https_srv.ca_pem.as_bytes())
            .expect("OIDC CA PEM"),
    );

    let audit_signer = ReceiptSigner::from_seed_bytes([0x71u8; 32]);
    let audit_pubkey = audit_signer.public_key_hex();
    let audit_store = Arc::new(ActionAuditStore::open_in_memory().unwrap());
    audit_store
        .record_signed_action(
            &audit_signer,
            AuditSurface::ControlPlane,
            "sre@acme.io",
            "canary.promote",
            "checkout-service",
            true,
            &json!({ "step_pct": 100 }),
        )
        .unwrap();

    let cp_server = Arc::new(
        ControlPlaneServer::new(
            Arc::new(JobQueue::open_in_memory().unwrap()),
            Arc::new(StateStore::open_in_memory().unwrap()),
            Arc::new(ClusterJobSigner::from_seed_bytes([0x72u8; 32])),
            ControlPlaneConfig::default(),
        )
        .with_jwks_verifier(Arc::clone(&jwks_verifier))
        .with_audit_store(Arc::clone(&audit_store), audit_signer),
    );

    let cp_handle = Arc::clone(&cp_server)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start ControlPlaneServer");
    let cp_url = format!("http://{}", cp_handle.local_addr());
    let http_client: HyperClient<_, Full<Bytes>> =
        HyperClient::builder(TokioExecutor::new()).build_http();

    let now = Utc::now().timestamp();
    let make_claims = |sub: &str| OidcTokenClaims {
        iss: https_origin.clone(),
        sub: sub.to_string(),
        aud: json!("makefast-prod-api"),
        exp: now + 600,
        iat: Some(now),
        nbf: Some(now - 5),
        email: Some(format!("{sub}@acme.io")),
        roles: vec!["platform-admin".to_string()],
    };

    // 1. Validate RS256 token (`kid = "key-1-rs256"`) -> triggers initial OIDC discovery + JWKS fetch over TLS 1.3
    let rs256_jwt = mint_rs256_oidc_jwt(&idp_rsa_priv, Some("key-1-rs256"), &make_claims("alice"))
        .expect("mint RS256 JWT");
    let resp_rs1 = http_client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{cp_url}/api/v1/audit"))
                .header(header::AUTHORIZATION, format!("Bearer {rs256_jwt}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_rs1.status(), StatusCode::OK);
    let body_rs1: AuditListResponse =
        serde_json::from_slice(&resp_rs1.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body_rs1.principal.as_ref().unwrap().subject, "alice");
    assert_eq!(body_rs1.entries.len(), 1);
    assert!(verify_action_audit_entry(&body_rs1.entries[0], &audit_pubkey).unwrap());
    assert_eq!(state.lock().unwrap().jwks_fetches, 1);

    // 2. Validate EdDSA token (`kid = idp_eddsa_signer.key_id()`) -> served from RwLock JWKS cache (still 1 fetch!)
    let eddsa_jwt = mint_eddsa_oidc_jwt(&idp_eddsa_signer, &make_claims("bob")).unwrap();
    let resp_ed = http_client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{cp_url}/api/v1/audit"))
                .header(header::AUTHORIZATION, format!("Bearer {eddsa_jwt}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_ed.status(), StatusCode::OK);
    assert_eq!(
        state.lock().unwrap().jwks_fetches,
        1,
        "cached JWKS must serve EdDSA verification without re-fetching"
    );

    // 3. Rotate IdP JWKS to `key-2-es256` (ECDSA P-256)!
    {
        let mut st = state.lock().unwrap();
        st.active_jwks = JwkSet {
            keys: vec![jwk_es256.clone()],
        };
    }
    tokio::time::sleep(Duration::from_millis(55)).await;

    let es256_jwt = mint_es256_oidc_jwt(&idp_p256_sign, Some("key-2-es256"), &make_claims("carol"))
        .expect("mint ES256 JWT");
    let resp_es = http_client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{cp_url}/api/v1/audit"))
                .header(header::AUTHORIZATION, format!("Bearer {es256_jwt}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp_es.status(),
        StatusCode::OK,
        "OidcJwksVerifier must auto-rotate JWKS on new ES256 kid"
    );
    let body_es: AuditListResponse =
        serde_json::from_slice(&resp_es.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body_es.principal.as_ref().unwrap().subject, "carol");
    assert_eq!(state.lock().unwrap().jwks_fetches, 2);

    // 4. Rate-limiting unknown `kid` flood: immediate unknown-kid token within min_refresh_interval
    //    must be rejected (`401`) WITHOUT triggering another IdP JWKS fetch!
    let other_p256 = P256SigningKey::from_bytes(&[0x99u8; 32].into()).unwrap();
    let unknown_kid_jwt = mint_es256_oidc_jwt(
        &other_p256,
        Some("unknown-attacker-kid"),
        &make_claims("eve"),
    )
    .unwrap();
    let resp_flood = http_client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{cp_url}/api/v1/audit"))
                .header(header::AUTHORIZATION, format!("Bearer {unknown_kid_jwt}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_flood.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        state.lock().unwrap().jwks_fetches,
        2,
        "unknown-kid DoS rate limiter must block immediate JWKS re-fetch"
    );

    // 5. Reject expired, wrong-aud, wrong-iss, `alg: none`, `HS256` confusion, and `kty`/`alg` mismatch
    let mut expired_claims = make_claims("expired-user");
    expired_claims.exp = now - 120;
    let expired_jwt =
        mint_es256_oidc_jwt(&idp_p256_sign, Some("key-2-es256"), &expired_claims).unwrap();

    let mut wrong_aud_claims = make_claims("wrong-aud-user");
    wrong_aud_claims.aud = json!("some-other-api");
    let wrong_aud_jwt =
        mint_es256_oidc_jwt(&idp_p256_sign, Some("key-2-es256"), &wrong_aud_claims).unwrap();

    let mut wrong_iss_claims = make_claims("wrong-iss-user");
    wrong_iss_claims.iss = "https://rogue-idp.example".to_string();
    let wrong_iss_jwt =
        mint_es256_oidc_jwt(&idp_p256_sign, Some("key-2-es256"), &wrong_iss_claims).unwrap();

    let none_hdr = URL_SAFE_NO_PAD.encode(br#"{"alg":"none","typ":"JWT","kid":"key-2-es256"}"#);
    let none_pay = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&make_claims("none-user")).unwrap());
    let alg_none_jwt = format!("{none_hdr}.{none_pay}.fakesig");

    let hs256_confused = mint_hs256_oidc_jwt(b"confused-hmac-secret", &make_claims("hs")).unwrap();

    // Direct unit check of `kty`/`alg` mismatch (`RS256` token claiming EC key's `kid`)
    let mismatched_kid_jwt =
        mint_rs256_oidc_jwt(&idp_rsa_priv, Some("key-2-es256"), &make_claims("mismatch")).unwrap();
    assert!(verify_jwt_with_jwks(
        &mismatched_kid_jwt,
        &JwkSet {
            keys: vec![jwk_es256]
        },
        &https_origin,
        "makefast-prod-api",
        0
    )
    .is_err());

    for (label, bad_jwt) in [
        ("expired", expired_jwt),
        ("wrong_aud", wrong_aud_jwt),
        ("wrong_iss", wrong_iss_jwt),
        ("alg_none", alg_none_jwt),
        ("hs256_confused", hs256_confused),
        ("kty_alg_mismatch", mismatched_kid_jwt),
    ] {
        let bad_resp = http_client
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!("{cp_url}/api/v1/audit"))
                    .header(header::AUTHORIZATION, format!("Bearer {bad_jwt}"))
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            bad_resp.status(),
            StatusCode::UNAUTHORIZED,
            "expected 401 Unauthorized for {label}"
        );
    }

    assert!(
        https_srv.tls13_handshakes.load(Ordering::Relaxed) >= 4,
        "multiple real TLS 1.3 handshakes must have completed"
    );

    cp_handle.shutdown().await;
}

// ===========================================================================
// Helper 2: Real PostgreSQL v3 Binary Wire-Protocol Mock Server (`TcpListener`)
// ===========================================================================

const PG_OID_BOOL: u32 = 16;
const PG_OID_INT8: u32 = 20;
const PG_OID_INT4: u32 = 23;
const PG_OID_TEXT: u32 = 25;

#[derive(Debug, Clone)]
enum PgVal {
    Null,
    Bool(bool),
    Int4(i32),
    Int8(i64),
    Text(String),
}

#[derive(Debug, Clone)]
struct PgJobRow {
    seq: u64,
    job_id: String,
    delivery_id: String,
    kind: String,
    status: String,
    repo: String,
    pr_number: Option<i64>,
    commit_sha: String,
    payload_json: String,
    worker_id: Option<String>,
    created_at_utc: String,
    updated_at_utc: String,
    attempts: i32,
    last_error: Option<String>,
}

#[derive(Debug, Clone)]
struct PgAuditRow {
    seq: u64,
    entry_json: String,
}

#[derive(Default)]
struct PgMockDatabase {
    next_seq: u64,
    tables_created: HashSet<String>,
    saw_for_update_skip_locked: bool,
    locked_job_ids: HashSet<String>,
    jobs: Vec<PgJobRow>,
    audits: Vec<PgAuditRow>,
    receipts: Vec<(String, String, String)>,
    pr_approvals: HashMap<(String, i64, String), String>,
}

#[derive(Debug, Clone)]
enum PgStmtKind {
    HealthCheck,
    InsertJob,
    ClaimNextJob,
    CompleteJob,
    GetJob,
    FailJob,
    ReclaimStaleLeases,
    ListJobs,
    InsertAudit,
    ListAudits,
    UpsertReceipt,
    ListReceipts,
    UpsertPrApproval,
    GetPrApproval,
}

#[derive(Debug, Clone)]
struct PgColSpec {
    name: &'static str,
    oid: u32,
    size: i16,
}

#[derive(Debug, Clone)]
struct PgPreparedStmt {
    kind: PgStmtKind,
    param_oids: Vec<u32>,
    cols: Vec<PgColSpec>,
}

#[derive(Debug, Clone)]
struct PgPortal {
    stmt: PgPreparedStmt,
    params: Vec<PgVal>,
    result_formats: Vec<i16>,
}

struct MockPgServer {
    addr: SocketAddr,
    db: Arc<Mutex<PgMockDatabase>>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl MockPgServer {
    fn postgres_url(&self) -> String {
        format!(
            "postgres://makefast@127.0.0.1:{}/makefast",
            self.addr.port()
        )
    }
}

impl Drop for MockPgServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

fn job_result_cols() -> Vec<PgColSpec> {
    vec![
        PgColSpec {
            name: "job_id",
            oid: PG_OID_TEXT,
            size: -1,
        },
        PgColSpec {
            name: "kind",
            oid: PG_OID_TEXT,
            size: -1,
        },
        PgColSpec {
            name: "status",
            oid: PG_OID_TEXT,
            size: -1,
        },
        PgColSpec {
            name: "repo",
            oid: PG_OID_TEXT,
            size: -1,
        },
        PgColSpec {
            name: "pr_number",
            oid: PG_OID_INT8,
            size: 8,
        },
        PgColSpec {
            name: "commit_sha",
            oid: PG_OID_TEXT,
            size: -1,
        },
        PgColSpec {
            name: "payload_json",
            oid: PG_OID_TEXT,
            size: -1,
        },
        PgColSpec {
            name: "worker_id",
            oid: PG_OID_TEXT,
            size: -1,
        },
        PgColSpec {
            name: "created_at_utc",
            oid: PG_OID_TEXT,
            size: -1,
        },
        PgColSpec {
            name: "updated_at_utc",
            oid: PG_OID_TEXT,
            size: -1,
        },
        PgColSpec {
            name: "attempts",
            oid: PG_OID_INT4,
            size: 4,
        },
        PgColSpec {
            name: "last_error",
            oid: PG_OID_TEXT,
            size: -1,
        },
    ]
}

fn classify_pg_statement(sql: &str, db: &Arc<Mutex<PgMockDatabase>>) -> PgPreparedStmt {
    let norm = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = norm.to_ascii_lowercase();

    if lower == "select 1" {
        PgPreparedStmt {
            kind: PgStmtKind::HealthCheck,
            param_oids: Vec::new(),
            cols: vec![PgColSpec {
                name: "?column?",
                oid: PG_OID_INT4,
                size: 4,
            }],
        }
    } else if lower.contains("for update skip locked") {
        db.lock().unwrap().saw_for_update_skip_locked = true;
        PgPreparedStmt {
            kind: PgStmtKind::ClaimNextJob,
            param_oids: vec![PG_OID_TEXT, PG_OID_TEXT],
            cols: job_result_cols(),
        }
    } else if lower.starts_with("insert into control_jobs") {
        PgPreparedStmt {
            kind: PgStmtKind::InsertJob,
            param_oids: vec![
                PG_OID_TEXT,
                PG_OID_TEXT,
                PG_OID_TEXT,
                PG_OID_TEXT,
                PG_OID_TEXT,
                PG_OID_INT8,
                PG_OID_TEXT,
                PG_OID_TEXT,
                PG_OID_TEXT,
                PG_OID_TEXT,
                PG_OID_TEXT,
                PG_OID_INT4,
                PG_OID_TEXT,
            ],
            cols: Vec::new(),
        }
    } else if lower.starts_with("update control_jobs set status = 'succeeded'") {
        PgPreparedStmt {
            kind: PgStmtKind::CompleteJob,
            param_oids: vec![PG_OID_TEXT, PG_OID_TEXT, PG_OID_TEXT],
            cols: Vec::new(),
        }
    } else if lower.starts_with("update control_jobs set status = 'failed'") {
        PgPreparedStmt {
            kind: PgStmtKind::FailJob,
            param_oids: vec![PG_OID_TEXT, PG_OID_TEXT, PG_OID_TEXT, PG_OID_TEXT],
            cols: Vec::new(),
        }
    } else if lower.starts_with("update control_jobs set status = 'pending'") {
        PgPreparedStmt {
            kind: PgStmtKind::ReclaimStaleLeases,
            param_oids: vec![PG_OID_TEXT, PG_OID_TEXT],
            cols: Vec::new(),
        }
    } else if lower.contains("from control_jobs")
        && lower.starts_with("select")
        && lower.contains("where job_id = $1")
    {
        PgPreparedStmt {
            kind: PgStmtKind::GetJob,
            param_oids: vec![PG_OID_TEXT],
            cols: job_result_cols(),
        }
    } else if lower.contains("from control_jobs") && lower.starts_with("select") {
        PgPreparedStmt {
            kind: PgStmtKind::ListJobs,
            param_oids: vec![PG_OID_INT8],
            cols: job_result_cols(),
        }
    } else if lower.starts_with("insert into control_audit_log") {
        PgPreparedStmt {
            kind: PgStmtKind::InsertAudit,
            param_oids: vec![
                PG_OID_TEXT,
                PG_OID_TEXT,
                PG_OID_TEXT,
                PG_OID_TEXT,
                PG_OID_TEXT,
                PG_OID_TEXT,
                PG_OID_BOOL,
                PG_OID_TEXT,
                PG_OID_TEXT,
                PG_OID_TEXT,
                PG_OID_TEXT,
                PG_OID_TEXT,
            ],
            cols: Vec::new(),
        }
    } else if lower.contains("from control_audit_log") && lower.starts_with("select") {
        PgPreparedStmt {
            kind: PgStmtKind::ListAudits,
            param_oids: vec![PG_OID_INT8],
            cols: vec![PgColSpec {
                name: "entry_json",
                oid: PG_OID_TEXT,
                size: -1,
            }],
        }
    } else if lower.starts_with("insert into control_receipts") {
        PgPreparedStmt {
            kind: PgStmtKind::UpsertReceipt,
            param_oids: vec![
                PG_OID_TEXT,
                PG_OID_TEXT,
                PG_OID_TEXT,
                PG_OID_TEXT,
                PG_OID_TEXT,
            ],
            cols: Vec::new(),
        }
    } else if lower.contains("from control_receipts") && lower.starts_with("select") {
        PgPreparedStmt {
            kind: PgStmtKind::ListReceipts,
            param_oids: vec![PG_OID_INT8],
            cols: vec![PgColSpec {
                name: "payload_json",
                oid: PG_OID_TEXT,
                size: -1,
            }],
        }
    } else if lower.starts_with("insert into control_pr_approvals") {
        PgPreparedStmt {
            kind: PgStmtKind::UpsertPrApproval,
            param_oids: vec![
                PG_OID_TEXT,
                PG_OID_INT8,
                PG_OID_TEXT,
                PG_OID_TEXT,
                PG_OID_BOOL,
                PG_OID_TEXT,
                PG_OID_TEXT,
                PG_OID_TEXT,
            ],
            cols: Vec::new(),
        }
    } else if lower.contains("from control_pr_approvals") && lower.starts_with("select") {
        PgPreparedStmt {
            kind: PgStmtKind::GetPrApproval,
            param_oids: vec![PG_OID_TEXT, PG_OID_INT8, PG_OID_TEXT],
            cols: vec![PgColSpec {
                name: "payload_json",
                oid: PG_OID_TEXT,
                size: -1,
            }],
        }
    } else {
        panic!("unexpected SQL statement in PG mock server: {norm}");
    }
}

fn pg_push_frame(out: &mut Vec<u8>, tag: u8, payload: &[u8]) {
    out.push(tag);
    let len = (payload.len() + 4) as i32;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
}

fn pg_push_param_status(out: &mut Vec<u8>, key: &str, val: &str) {
    let mut p = Vec::new();
    p.extend_from_slice(key.as_bytes());
    p.push(0);
    p.extend_from_slice(val.as_bytes());
    p.push(0);
    pg_push_frame(out, b'S', &p);
}

fn pg_push_command_complete(out: &mut Vec<u8>, tag_str: &str) {
    let mut p = Vec::with_capacity(tag_str.len() + 1);
    p.extend_from_slice(tag_str.as_bytes());
    p.push(0);
    pg_push_frame(out, b'C', &p);
}

fn pg_push_row_description(out: &mut Vec<u8>, cols: &[PgColSpec], formats: &[i16]) {
    let mut p = Vec::new();
    p.extend_from_slice(&(cols.len() as i16).to_be_bytes());
    for (idx, col) in cols.iter().enumerate() {
        let fmt = formats.get(idx).copied().unwrap_or(0);
        p.extend_from_slice(col.name.as_bytes());
        p.push(0);
        p.extend_from_slice(&0_i32.to_be_bytes()); // table OID
        p.extend_from_slice(&0_i16.to_be_bytes()); // attr num
        p.extend_from_slice(&(col.oid as i32).to_be_bytes());
        p.extend_from_slice(&col.size.to_be_bytes());
        p.extend_from_slice(&(-1_i32).to_be_bytes()); // type mod
        p.extend_from_slice(&fmt.to_be_bytes());
    }
    pg_push_frame(out, b'T', &p);
}

fn pg_push_data_row(out: &mut Vec<u8>, values: &[PgVal], formats: &[i16]) {
    let mut p = Vec::new();
    p.extend_from_slice(&(values.len() as i16).to_be_bytes());
    for (idx, val) in values.iter().enumerate() {
        let fmt = formats.get(idx).copied().unwrap_or(0);
        match val {
            PgVal::Null => p.extend_from_slice(&(-1_i32).to_be_bytes()),
            PgVal::Text(s) => {
                let b = s.as_bytes();
                p.extend_from_slice(&(b.len() as i32).to_be_bytes());
                p.extend_from_slice(b);
            }
            PgVal::Int8(n) => {
                if fmt == 1 {
                    p.extend_from_slice(&8_i32.to_be_bytes());
                    p.extend_from_slice(&n.to_be_bytes());
                } else {
                    let s = n.to_string();
                    p.extend_from_slice(&(s.len() as i32).to_be_bytes());
                    p.extend_from_slice(s.as_bytes());
                }
            }
            PgVal::Int4(n) => {
                if fmt == 1 {
                    p.extend_from_slice(&4_i32.to_be_bytes());
                    p.extend_from_slice(&n.to_be_bytes());
                } else {
                    let s = n.to_string();
                    p.extend_from_slice(&(s.len() as i32).to_be_bytes());
                    p.extend_from_slice(s.as_bytes());
                }
            }
            PgVal::Bool(b) => {
                if fmt == 1 {
                    p.extend_from_slice(&1_i32.to_be_bytes());
                    p.push(u8::from(*b));
                } else {
                    let ch = if *b { b"t" } else { b"f" };
                    p.extend_from_slice(&1_i32.to_be_bytes());
                    p.extend_from_slice(ch);
                }
            }
        }
    }
    pg_push_frame(out, b'D', &p);
}

fn read_cstring(buf: &[u8], cursor: &mut usize) -> String {
    let start = *cursor;
    while *cursor < buf.len() && buf[*cursor] != 0 {
        *cursor += 1;
    }
    let s = String::from_utf8_lossy(&buf[start..*cursor]).into_owned();
    if *cursor < buf.len() {
        *cursor += 1;
    }
    s
}

fn read_i16_be(buf: &[u8], cursor: &mut usize) -> i16 {
    let arr: [u8; 2] = buf[*cursor..*cursor + 2].try_into().unwrap();
    *cursor += 2;
    i16::from_be_bytes(arr)
}

fn read_i32_be(buf: &[u8], cursor: &mut usize) -> i32 {
    let arr: [u8; 4] = buf[*cursor..*cursor + 4].try_into().unwrap();
    *cursor += 4;
    i32::from_be_bytes(arr)
}

fn decode_pg_param(raw: Option<&[u8]>, fmt: i16, oid: u32) -> PgVal {
    let Some(bytes) = raw else {
        return PgVal::Null;
    };
    match oid {
        PG_OID_TEXT => PgVal::Text(String::from_utf8_lossy(bytes).into_owned()),
        PG_OID_INT8 => {
            if fmt == 1 {
                let arr: [u8; 8] = bytes.try_into().unwrap();
                PgVal::Int8(i64::from_be_bytes(arr))
            } else {
                PgVal::Int8(std::str::from_utf8(bytes).unwrap().parse().unwrap())
            }
        }
        PG_OID_INT4 => {
            if fmt == 1 {
                let arr: [u8; 4] = bytes.try_into().unwrap();
                PgVal::Int4(i32::from_be_bytes(arr))
            } else {
                PgVal::Int4(std::str::from_utf8(bytes).unwrap().parse().unwrap())
            }
        }
        PG_OID_BOOL => {
            if fmt == 1 {
                PgVal::Bool(bytes[0] != 0)
            } else {
                PgVal::Bool(matches!(bytes, b"t" | b"true" | b"1"))
            }
        }
        other => panic!("unsupported OID {other}"),
    }
}

fn job_row_to_pg_vals(r: &PgJobRow) -> Vec<PgVal> {
    vec![
        PgVal::Text(r.job_id.clone()),
        PgVal::Text(r.kind.clone()),
        PgVal::Text(r.status.clone()),
        PgVal::Text(r.repo.clone()),
        r.pr_number.map_or(PgVal::Null, PgVal::Int8),
        PgVal::Text(r.commit_sha.clone()),
        PgVal::Text(r.payload_json.clone()),
        r.worker_id.clone().map_or(PgVal::Null, PgVal::Text),
        PgVal::Text(r.created_at_utc.clone()),
        PgVal::Text(r.updated_at_utc.clone()),
        PgVal::Int4(r.attempts),
        r.last_error.clone().map_or(PgVal::Null, PgVal::Text),
    ]
}

fn val_str(v: &PgVal) -> String {
    match v {
        PgVal::Text(s) => s.clone(),
        other => panic!("expected PgVal::Text, got {other:?}"),
    }
}

fn val_opt_str(v: &PgVal) -> Option<String> {
    match v {
        PgVal::Null => None,
        PgVal::Text(s) => Some(s.clone()),
        other => panic!("expected optional PgVal::Text, got {other:?}"),
    }
}

fn val_opt_i64(v: &PgVal) -> Option<i64> {
    match v {
        PgVal::Null => None,
        PgVal::Int8(n) => Some(*n),
        other => panic!("expected optional PgVal::Int8, got {other:?}"),
    }
}

fn val_i64(v: &PgVal) -> i64 {
    match v {
        PgVal::Int8(n) => *n,
        other => panic!("expected PgVal::Int8, got {other:?}"),
    }
}

fn val_i32(v: &PgVal) -> i32 {
    match v {
        PgVal::Int4(n) => *n,
        other => panic!("expected PgVal::Int4, got {other:?}"),
    }
}

fn val_bool(v: &PgVal) -> bool {
    match v {
        PgVal::Bool(b) => *b,
        other => panic!("expected PgVal::Bool, got {other:?}"),
    }
}

fn execute_pg_portal(portal: &PgPortal, db: &Arc<Mutex<PgMockDatabase>>, out: &mut Vec<u8>) {
    let mut guard = db.lock().unwrap();
    let p = &portal.params;

    match portal.stmt.kind {
        PgStmtKind::HealthCheck => {
            pg_push_data_row(out, &[PgVal::Int4(1)], &portal.result_formats);
            pg_push_command_complete(out, "SELECT 1");
        }
        PgStmtKind::GetJob => {
            let job_id = val_str(&p[0]);
            if let Some(row) = guard.jobs.iter().find(|j| j.job_id == job_id) {
                let vals = job_row_to_pg_vals(row);
                pg_push_data_row(out, &vals, &portal.result_formats);
                pg_push_command_complete(out, "SELECT 1");
            } else {
                pg_push_command_complete(out, "SELECT 0");
            }
        }
        PgStmtKind::FailJob => {
            let err_msg = val_str(&p[0]);
            let now_utc = val_str(&p[1]);
            let job_id = val_str(&p[2]);
            let worker_id = val_str(&p[3]);
            let mut updated = 0;
            for row in &mut guard.jobs {
                if row.job_id == job_id
                    && row.worker_id.as_deref() == Some(worker_id.as_str())
                    && row.status == "running"
                {
                    row.status = "failed".to_string();
                    row.last_error = Some(err_msg.clone());
                    row.updated_at_utc = now_utc.clone();
                    updated = 1;
                    break;
                }
            }
            pg_push_command_complete(out, &format!("UPDATE {updated}"));
        }
        PgStmtKind::ReclaimStaleLeases => {
            let now_utc = val_str(&p[0]);
            let cutoff_utc = val_str(&p[1]);
            let mut updated = 0;
            for row in &mut guard.jobs {
                if row.status == "running" && row.updated_at_utc < cutoff_utc {
                    row.status = "pending".to_string();
                    row.worker_id = None;
                    row.updated_at_utc = now_utc.clone();
                    if row.last_error.is_none() {
                        row.last_error = Some("lease expired and reclaimed".to_string());
                    }
                    updated += 1;
                }
            }
            pg_push_command_complete(out, &format!("UPDATE {updated}"));
        }
        PgStmtKind::InsertJob => {
            let delivery_id = val_str(&p[1]);
            let job_id = val_str(&p[0]);
            if guard
                .jobs
                .iter()
                .any(|j| j.delivery_id == delivery_id || j.job_id == job_id)
            {
                pg_push_command_complete(out, "INSERT 0 0");
            } else {
                guard.next_seq += 1;
                let seq = guard.next_seq;
                guard.jobs.push(PgJobRow {
                    seq,
                    job_id,
                    delivery_id,
                    kind: val_str(&p[2]),
                    status: val_str(&p[3]),
                    repo: val_str(&p[4]),
                    pr_number: val_opt_i64(&p[5]),
                    commit_sha: val_str(&p[6]),
                    payload_json: val_str(&p[7]),
                    worker_id: val_opt_str(&p[8]),
                    created_at_utc: val_str(&p[9]),
                    updated_at_utc: val_str(&p[10]),
                    attempts: val_i32(&p[11]),
                    last_error: val_opt_str(&p[12]),
                });
                pg_push_command_complete(out, "INSERT 0 1");
            }
        }
        PgStmtKind::ClaimNextJob => {
            let worker_id = val_str(&p[0]);
            let now_utc = val_str(&p[1]);
            // Order pending jobs by `(created_at_utc ASC, seq ASC)`, skipping any row in `locked_job_ids`
            // (`FOR UPDATE SKIP LOCKED` semantics!)
            let mut candidate_indices: Vec<usize> = guard
                .jobs
                .iter()
                .enumerate()
                .filter(|(_, j)| j.status == "pending" && !guard.locked_job_ids.contains(&j.job_id))
                .map(|(i, _)| i)
                .collect();
            candidate_indices.sort_by(|&a, &b| {
                let ja = &guard.jobs[a];
                let jb = &guard.jobs[b];
                ja.created_at_utc
                    .cmp(&jb.created_at_utc)
                    .then_with(|| ja.seq.cmp(&jb.seq))
            });

            if let Some(&idx) = candidate_indices.first() {
                let row = &mut guard.jobs[idx];
                row.status = "running".to_string();
                row.worker_id = Some(worker_id);
                row.attempts += 1;
                row.updated_at_utc = now_utc;
                let vals = job_row_to_pg_vals(row);
                pg_push_data_row(out, &vals, &portal.result_formats);
                pg_push_command_complete(out, "UPDATE 1");
            } else {
                pg_push_command_complete(out, "UPDATE 0");
            }
        }
        PgStmtKind::CompleteJob => {
            let now_utc = val_str(&p[0]);
            let job_id = val_str(&p[1]);
            let worker_id = val_str(&p[2]);
            let mut updated = 0;
            for row in &mut guard.jobs {
                if row.job_id == job_id
                    && row.worker_id.as_deref() == Some(worker_id.as_str())
                    && row.status == "running"
                {
                    row.status = "succeeded".to_string();
                    row.updated_at_utc = now_utc.clone();
                    updated = 1;
                    break;
                }
            }
            pg_push_command_complete(out, &format!("UPDATE {updated}"));
        }
        PgStmtKind::ListJobs => {
            let limit = val_i64(&p[0]).max(0) as usize;
            let mut sorted: Vec<PgJobRow> = guard.jobs.clone();
            sorted.sort_by_key(|b| std::cmp::Reverse(b.seq));
            let mut count = 0usize;
            for row in sorted.into_iter().take(limit) {
                let vals = job_row_to_pg_vals(&row);
                pg_push_data_row(out, &vals, &portal.result_formats);
                count += 1;
            }
            pg_push_command_complete(out, &format!("SELECT {count}"));
        }
        PgStmtKind::InsertAudit => {
            guard.next_seq += 1;
            let seq = guard.next_seq;
            let _audit_id = val_str(&p[0]);
            let _allowed = val_bool(&p[6]);
            let entry_json = val_str(&p[11]);
            guard.audits.push(PgAuditRow { seq, entry_json });
            pg_push_command_complete(out, "INSERT 0 1");
        }
        PgStmtKind::ListAudits => {
            let limit = val_i64(&p[0]).max(0) as usize;
            let mut sorted = guard.audits.clone();
            sorted.sort_by_key(|b| std::cmp::Reverse(b.seq));
            let mut count = 0usize;
            for row in sorted.into_iter().take(limit) {
                pg_push_data_row(out, &[PgVal::Text(row.entry_json)], &portal.result_formats);
                count += 1;
            }
            pg_push_command_complete(out, &format!("SELECT {count}"));
        }
        PgStmtKind::UpsertReceipt => {
            let receipt_id = val_str(&p[0]);
            let created_at = val_str(&p[1]);
            let payload_json = val_str(&p[4]);
            if let Some(existing) = guard
                .receipts
                .iter_mut()
                .find(|(id, _, _)| id == &receipt_id)
            {
                existing.1 = created_at;
                existing.2 = payload_json;
            } else {
                guard.receipts.push((receipt_id, created_at, payload_json));
            }
            pg_push_command_complete(out, "INSERT 0 1");
        }
        PgStmtKind::ListReceipts => {
            let limit = val_i64(&p[0]).max(0) as usize;
            let mut sorted = guard.receipts.clone();
            sorted.sort_by(|a, b| b.1.cmp(&a.1));
            let mut count = 0usize;
            for (_, _, payload_json) in sorted.into_iter().take(limit) {
                pg_push_data_row(out, &[PgVal::Text(payload_json)], &portal.result_formats);
                count += 1;
            }
            pg_push_command_complete(out, &format!("SELECT {count}"));
        }
        PgStmtKind::UpsertPrApproval => {
            let repo = val_str(&p[0]);
            let pr_num = val_i64(&p[1]);
            let sha = val_str(&p[2]);
            let _approved = val_bool(&p[4]);
            let payload_json = val_str(&p[7]);
            guard.pr_approvals.insert((repo, pr_num, sha), payload_json);
            pg_push_command_complete(out, "INSERT 0 1");
        }
        PgStmtKind::GetPrApproval => {
            let repo = val_str(&p[0]);
            let pr_num = val_i64(&p[1]);
            let sha = val_str(&p[2]);
            if let Some(payload_json) = guard.pr_approvals.get(&(repo, pr_num, sha)).cloned() {
                pg_push_data_row(out, &[PgVal::Text(payload_json)], &portal.result_formats);
                pg_push_command_complete(out, "SELECT 1");
            } else {
                pg_push_command_complete(out, "SELECT 0");
            }
        }
    }
}

async fn handle_pg_wire_connection(mut stream: TcpStream, db: Arc<Mutex<PgMockDatabase>>) {
    // 1. Read PG v3 StartupMessage (handling optional SSLRequest `80877103`)
    let Ok(first_len) = stream.read_i32().await else {
        return;
    };
    let Ok(first_code) = stream.read_i32().await else {
        return;
    };

    let startup_rem = if first_len == 8 && first_code == 80_877_103 {
        if stream.write_all(b"N").await.is_err() || stream.flush().await.is_err() {
            return;
        }
        let Ok(real_len) = stream.read_i32().await else {
            return;
        };
        let Ok(proto_ver) = stream.read_i32().await else {
            return;
        };
        assert_eq!(
            proto_ver, 196_608,
            "expected PostgreSQL v3.0 StartupMessage"
        );
        (real_len - 8) as usize
    } else {
        assert_eq!(
            first_code, 196_608,
            "expected PostgreSQL v3.0 StartupMessage"
        );
        (first_len - 8) as usize
    };

    handle_pg_wire_session(stream, startup_rem, db).await;
}

async fn handle_pg_tls13_wire_connection(
    mut tcp_stream: TcpStream,
    acceptor: TlsAcceptor,
    tls13_count: Arc<AtomicUsize>,
    db: Arc<Mutex<PgMockDatabase>>,
) {
    let Ok(first_len) = tcp_stream.read_i32().await else {
        return;
    };
    let Ok(first_code) = tcp_stream.read_i32().await else {
        return;
    };
    assert_eq!(
        (first_len, first_code),
        (8, 80_877_103),
        "TLS PostgreSQL client must open with 8-byte SSLRequest (80877103)"
    );
    if tcp_stream.write_all(b"S").await.is_err() || tcp_stream.flush().await.is_err() {
        return;
    }

    let Ok(mut tls_stream) = acceptor.accept(tcp_stream).await else {
        return;
    };
    assert_eq!(
        tls_stream.get_ref().1.protocol_version(),
        Some(rustls::ProtocolVersion::TLSv1_3),
        "PostgreSQL wire connection must negotiate TLS 1.3"
    );
    tls13_count.fetch_add(1, Ordering::Relaxed);

    let Ok(real_len) = tls_stream.read_i32().await else {
        return;
    };
    let Ok(proto_ver) = tls_stream.read_i32().await else {
        return;
    };
    assert_eq!(
        proto_ver, 196_608,
        "expected PostgreSQL v3.0 StartupMessage inside TLS 1.3 tunnel"
    );
    let startup_rem = (real_len - 8) as usize;
    handle_pg_wire_session(tls_stream, startup_rem, db).await;
}

async fn handle_pg_wire_session<S>(
    mut stream: S,
    startup_rem: usize,
    db: Arc<Mutex<PgMockDatabase>>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut startup_params = vec![0u8; startup_rem];
    if stream.read_exact(&mut startup_params).await.is_err() {
        return;
    }

    // 2. Send AuthenticationOk + ParameterStatus + BackendKeyData + ReadyForQuery
    let mut handshake = Vec::new();
    pg_push_frame(&mut handshake, b'R', &0_i32.to_be_bytes());
    pg_push_param_status(&mut handshake, "client_encoding", "UTF8");
    pg_push_param_status(&mut handshake, "DateStyle", "ISO, MDY");
    pg_push_param_status(&mut handshake, "integer_datetimes", "on");
    pg_push_param_status(&mut handshake, "server_version", "16.4");
    let mut key_data = Vec::new();
    key_data.extend_from_slice(&4242_i32.to_be_bytes());
    key_data.extend_from_slice(&9999_i32.to_be_bytes());
    pg_push_frame(&mut handshake, b'K', &key_data);
    pg_push_frame(&mut handshake, b'Z', b"I");
    if stream.write_all(&handshake).await.is_err() || stream.flush().await.is_err() {
        return;
    }

    // 3. Process SimpleQuery (`Q`) and Extended Query (`P`, `B`, `D`, `E`, `C`, `H`, `S`, `X`)
    let mut stmts: HashMap<String, PgPreparedStmt> = HashMap::new();
    let mut portals: HashMap<String, PgPortal> = HashMap::new();
    let mut out_buf: Vec<u8> = Vec::new();

    while let Ok(tag) = stream.read_u8().await {
        let Ok(msg_len) = stream.read_i32().await else {
            break;
        };
        let body_len = (msg_len - 4).max(0) as usize;
        let mut payload = vec![0u8; body_len];
        if body_len > 0 && stream.read_exact(&mut payload).await.is_err() {
            break;
        }

        match tag {
            b'Q' => {
                let mut cur = 0;
                let sql_batch = read_cstring(&payload, &mut cur);
                {
                    let mut guard = db.lock().unwrap();
                    let lower = sql_batch.to_ascii_lowercase();
                    for tbl in [
                        "control_jobs",
                        "control_audit_log",
                        "control_receipts",
                        "control_pr_approvals",
                    ] {
                        if lower.contains(&format!("create table if not exists {tbl}")) {
                            guard.tables_created.insert(tbl.to_string());
                        }
                    }
                }
                for stmt_str in sql_batch.split(';') {
                    let trimmed = stmt_str.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let upper = trimmed.to_ascii_uppercase();
                    if upper.starts_with("CREATE TABLE") {
                        pg_push_command_complete(&mut out_buf, "CREATE TABLE");
                    } else if upper.starts_with("CREATE INDEX") {
                        pg_push_command_complete(&mut out_buf, "CREATE INDEX");
                    } else {
                        pg_push_command_complete(&mut out_buf, "OK");
                    }
                }
                pg_push_frame(&mut out_buf, b'Z', b"I");
                if stream.write_all(&out_buf).await.is_err() || stream.flush().await.is_err() {
                    break;
                }
                out_buf.clear();
            }
            b'P' => {
                let mut cur = 0;
                let stmt_name = read_cstring(&payload, &mut cur);
                let sql = read_cstring(&payload, &mut cur);
                let _num_types = read_i16_be(&payload, &mut cur);
                let classified = classify_pg_statement(&sql, &db);
                stmts.insert(stmt_name, classified);
                pg_push_frame(&mut out_buf, b'1', &[]);
            }
            b'D' => {
                let kind = payload[0];
                let mut cur = 1;
                let name = read_cstring(&payload, &mut cur);
                if kind == b'S' {
                    let stmt = stmts.get(&name).expect("prepared statement exists");
                    let mut pd = Vec::new();
                    pd.extend_from_slice(&(stmt.param_oids.len() as i16).to_be_bytes());
                    for &oid in &stmt.param_oids {
                        pd.extend_from_slice(&(oid as i32).to_be_bytes());
                    }
                    pg_push_frame(&mut out_buf, b't', &pd);
                    if stmt.cols.is_empty() {
                        pg_push_frame(&mut out_buf, b'n', &[]);
                    } else {
                        let zeros = vec![0_i16; stmt.cols.len()];
                        pg_push_row_description(&mut out_buf, &stmt.cols, &zeros);
                    }
                } else {
                    let portal = portals.get(&name).expect("portal exists");
                    if portal.stmt.cols.is_empty() {
                        pg_push_frame(&mut out_buf, b'n', &[]);
                    } else {
                        pg_push_row_description(
                            &mut out_buf,
                            &portal.stmt.cols,
                            &portal.result_formats,
                        );
                    }
                }
            }
            b'B' => {
                let mut cur = 0;
                let portal_name = read_cstring(&payload, &mut cur);
                let stmt_name = read_cstring(&payload, &mut cur);
                let stmt = stmts.get(&stmt_name).expect("bound stmt exists").clone();

                let n_pfmt = read_i16_be(&payload, &mut cur) as usize;
                let mut pfmts = Vec::with_capacity(n_pfmt);
                for _ in 0..n_pfmt {
                    pfmts.push(read_i16_be(&payload, &mut cur));
                }

                let n_params = read_i16_be(&payload, &mut cur) as usize;
                assert_eq!(n_params, stmt.param_oids.len());
                let mut decoded_params = Vec::with_capacity(n_params);
                for i in 0..n_params {
                    let fmt = match pfmts.len() {
                        0 => 0,
                        1 => pfmts[0],
                        _ => pfmts[i],
                    };
                    let plen = read_i32_be(&payload, &mut cur);
                    let raw_opt = if plen < 0 {
                        None
                    } else {
                        let ulen = plen as usize;
                        let slice = &payload[cur..cur + ulen];
                        cur += ulen;
                        Some(slice)
                    };
                    decoded_params.push(decode_pg_param(raw_opt, fmt, stmt.param_oids[i]));
                }

                let n_rfmt = read_i16_be(&payload, &mut cur) as usize;
                let mut raw_rfmts = Vec::with_capacity(n_rfmt);
                for _ in 0..n_rfmt {
                    raw_rfmts.push(read_i16_be(&payload, &mut cur));
                }
                let resolved_rfmts: Vec<i16> = (0..stmt.cols.len())
                    .map(|i| match raw_rfmts.len() {
                        0 => 0,
                        1 => raw_rfmts[0],
                        _ => raw_rfmts[i],
                    })
                    .collect();

                portals.insert(
                    portal_name,
                    PgPortal {
                        stmt,
                        params: decoded_params,
                        result_formats: resolved_rfmts,
                    },
                );
                pg_push_frame(&mut out_buf, b'2', &[]);
            }
            b'E' => {
                let mut cur = 0;
                let portal_name = read_cstring(&payload, &mut cur);
                let _max_rows = read_i32_be(&payload, &mut cur);
                let portal = portals.get(&portal_name).expect("execute portal").clone();
                execute_pg_portal(&portal, &db, &mut out_buf);
            }
            b'C' => {
                let kind = payload[0];
                let mut cur = 1;
                let name = read_cstring(&payload, &mut cur);
                if kind == b'S' {
                    stmts.remove(&name);
                } else {
                    portals.remove(&name);
                }
                pg_push_frame(&mut out_buf, b'3', &[]);
            }
            b'H' => {
                if !out_buf.is_empty() {
                    if stream.write_all(&out_buf).await.is_err() || stream.flush().await.is_err() {
                        break;
                    }
                    out_buf.clear();
                }
            }
            b'S' => {
                pg_push_frame(&mut out_buf, b'Z', b"I");
                if stream.write_all(&out_buf).await.is_err() || stream.flush().await.is_err() {
                    break;
                }
                out_buf.clear();
            }
            b'X' => break,
            other => panic!("unexpected PG frontend message tag: {}", char::from(other)),
        }
    }
}

async fn spawn_mock_pg_v3_server() -> MockPgServer {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind PG mock listener");
    let addr = listener.local_addr().expect("local_addr");
    let db = Arc::new(Mutex::new(PgMockDatabase::default()));
    let db_srv = Arc::clone(&db);
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { continue; };
                    let _ = stream.set_nodelay(true);
                    let db_conn = Arc::clone(&db_srv);
                    tokio::spawn(async move {
                        handle_pg_wire_connection(stream, db_conn).await;
                    });
                }
            }
        }
    });

    MockPgServer {
        addr,
        db,
        shutdown_tx: Some(shutdown_tx),
    }
}

// ===========================================================================
// Test 2: Real `tokio-postgres` Wire Protocol E2E (`PostgresControlStore` +
//         `ControlPlaneServer` `.with_postgres_store(...)`)
// ===========================================================================

#[tokio::test]
async fn postgres_v3_wire_protocol_control_store_and_http_server_e2e() {
    let pg_srv = spawn_mock_pg_v3_server().await;
    let pg_url = pg_srv.postgres_url();

    // 1. Connect via real `tokio-postgres` over TCP & initialize DDL schema (`SimpleQuery`)
    let pg_store = Arc::new(
        PostgresControlStore::connect_notls(&pg_url)
            .await
            .expect("connect_notls over PG v3 binary wire protocol"),
    );
    assert!(!pg_store.is_closed());

    pg_store
        .ensure_schema()
        .await
        .expect("ensure_schema executes PG DDL");
    {
        let created = pg_srv.db.lock().unwrap().tables_created.clone();
        for expected_tbl in [
            "control_jobs",
            "control_audit_log",
            "control_receipts",
            "control_pr_approvals",
        ] {
            assert!(
                created.contains(expected_tbl),
                "missing DDL table `{expected_tbl}`"
            );
        }
    }

    // 2. Enqueue jobs (`ON CONFLICT (delivery_id) DO NOTHING`) + verify `FOR UPDATE SKIP LOCKED`!
    let job_1 = ControlJob {
        job_id: "job-pg-001".to_string(),
        kind: JobKind::PrProof,
        status: JobStatus::Pending,
        repo: "acme/payments".to_string(),
        pr_number: Some(101),
        commit_sha: "sha101".to_string(),
        payload_json: r#"{"pr":101}"#.to_string(),
        worker_id: None,
        created_at_utc: "2026-11-29T10:00:00Z".to_string(),
        updated_at_utc: "2026-11-29T10:00:00Z".to_string(),
        attempts: 0,
        last_error: None,
    };
    let job_2 = ControlJob {
        job_id: "job-pg-002".to_string(),
        kind: JobKind::MergeGroupProof,
        status: JobStatus::Pending,
        repo: "acme/payments".to_string(),
        pr_number: None,
        commit_sha: "sha102".to_string(),
        payload_json: r#"{"mg":true}"#.to_string(),
        worker_id: None,
        created_at_utc: "2026-11-29T10:00:01Z".to_string(),
        updated_at_utc: "2026-11-29T10:00:01Z".to_string(),
        attempts: 0,
        last_error: None,
    };

    assert!(pg_store.enqueue_job(&job_1).await.expect("insert job_1"));
    assert!(
        !pg_store
            .enqueue_job(&job_1)
            .await
            .expect("duplicate delivery_id skipped"),
        "ON CONFLICT (delivery_id) DO NOTHING must return false on duplicate"
    );
    assert!(pg_store.enqueue_job(&job_2).await.expect("insert job_2"));

    // Simulate another worker holding a row lock on `job-pg-001`: `FOR UPDATE SKIP LOCKED`
    // must immediately skip `job-pg-001` and claim `job-pg-002`!
    pg_srv
        .db
        .lock()
        .unwrap()
        .locked_job_ids
        .insert("job-pg-001".to_string());

    let claimed_skip = pg_store
        .claim_next_job("vpc-worker-a")
        .await
        .expect("claim_next_job")
        .expect("should claim unlocked job_2");
    assert_eq!(claimed_skip.job_id, "job-pg-002");
    assert_eq!(claimed_skip.status, JobStatus::Running);
    assert_eq!(claimed_skip.worker_id.as_deref(), Some("vpc-worker-a"));
    assert_eq!(claimed_skip.attempts, 1);
    assert!(pg_srv.db.lock().unwrap().saw_for_update_skip_locked);

    // Release simulated row lock on `job-pg-001` -> next worker claims `job-pg-001`!
    pg_srv.db.lock().unwrap().locked_job_ids.clear();
    let claimed_1 = pg_store
        .claim_next_job("vpc-worker-b")
        .await
        .expect("claim unlocked job_1")
        .expect("job_1");
    assert_eq!(claimed_1.job_id, "job-pg-001");
    assert!(pg_store
        .claim_next_job("vpc-worker-c")
        .await
        .expect("empty queue")
        .is_none());

    // Wrong worker cannot complete `job-pg-002`; owning worker `vpc-worker-a` succeeds!
    assert!(!pg_store
        .complete_job("job-pg-002", "wrong-worker")
        .await
        .unwrap());
    assert!(pg_store
        .complete_job("job-pg-002", "vpc-worker-a")
        .await
        .unwrap());
    assert!(pg_store
        .complete_job("job-pg-001", "vpc-worker-b")
        .await
        .unwrap());

    // Verify receipts & PR approvals persistence over `tokio-postgres`
    let signer = ReceiptSigner::from_seed_bytes([0x81u8; 32]);
    let rcpt = sign_receipt(
        &signer,
        &ProofBundleInput {
            repo: "acme/payments".to_string(),
            pr_number: Some(101),
            base_commit: "base101".to_string(),
            candidate_commit: "sha101".to_string(),
            change_category: None,
            environment: Some("production".to_string()),
            triggering_actor: "ci".to_string(),
            approving_actor: Some("reviewer".to_string()),
            tri_fork: None,
            browser: None,
            iac: None,
            sql_lint: None,
            external_signals: Vec::new(),
        },
        GateDecision {
            effective_mode: ApprovalMode::Ask,
            computed_risk: RiskLevel::Low,
            checks_passed: true,
            distinct_approver_satisfied: true,
            action: GateAction::AutoMergeAllowed,
            reasons: vec!["green".to_string()],
        },
    )
    .unwrap();
    pg_store.save_receipt(&rcpt).await.expect("save_receipt");
    assert_eq!(pg_store.list_receipts(10).await.unwrap().len(), 1);

    let approval = PrApprovalRecord {
        repo: "acme/payments".to_string(),
        pr_number: 101,
        commit_sha: "sha101".to_string(),
        actor_handle: "staff-reviewer".to_string(),
        approved: true,
        source: "github".to_string(),
        recorded_at_utc: "2026-11-29T10:05:00Z".to_string(),
    };
    pg_store
        .record_pr_approval(&approval)
        .await
        .expect("record_pr_approval");
    assert_eq!(
        pg_store
            .get_pr_approval("acme/payments", 101, "sha101")
            .await
            .unwrap()
            .as_ref(),
        Some(&approval)
    );

    // 3. Wire `PostgresControlStore` into live `ControlPlaneServer` and run full webhook -> claim -> complete -> audit flow!
    let webhook_secret = b"pg_wh_secret_2026".to_vec();
    let agent_token = "pg-vpc-agent-token".to_string();
    let job_signer = Arc::new(ClusterJobSigner::from_seed_bytes([0x82u8; 32]));
    let audit_pubkey = signer.public_key_hex();

    let server = Arc::new(
        ControlPlaneServer::new(
            Arc::new(JobQueue::open_in_memory().unwrap()),
            Arc::new(StateStore::open_in_memory().unwrap()),
            Arc::clone(&job_signer),
            ControlPlaneConfig {
                webhook_secret: Some(webhook_secret.clone()),
                agent_bearer_token: Some(agent_token.clone()),
            },
        )
        .with_postgres_store(Arc::clone(&pg_store))
        .with_postgres_audit_signer(signer),
    );

    let handle = Arc::clone(&server)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let base_url = format!("http://{}", handle.local_addr());
    let client: HyperClient<_, Full<Bytes>> =
        HyperClient::builder(TokioExecutor::new()).build_http();

    let wh_body = json!({
        "action": "opened",
        "number": 205,
        "repository": { "full_name": "acme/payments" },
        "pull_request": { "head": { "sha": "pgwhsha205" } }
    })
    .to_string();
    let wh_sig = compute_github_signature(&webhook_secret, wh_body.as_bytes());

    let wh_resp_1 = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base_url}/webhooks/github"))
                .header("X-GitHub-Event", "pull_request")
                .header("X-GitHub-Delivery", "delivery-uuid-205")
                .header("X-Hub-Signature-256", &wh_sig)
                .body(Full::new(Bytes::from(wh_body.clone())))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(wh_resp_1.status(), StatusCode::ACCEPTED);

    // Duplicate `X-GitHub-Delivery` UUID -> idempotently ignored (`200 OK`, `queued: false`)!
    let wh_resp_dup = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base_url}/webhooks/github"))
                .header("X-GitHub-Event", "pull_request")
                .header("X-GitHub-Delivery", "delivery-uuid-205")
                .header("X-Hub-Signature-256", &wh_sig)
                .body(Full::new(Bytes::from(wh_body)))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(wh_resp_dup.status(), StatusCode::OK);

    // Claim via `/api/v1/jobs/claim` -> backed by `PostgresControlStore`!
    let claim_http = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base_url}/api/v1/jobs/claim"))
                .header(header::AUTHORIZATION, format!("Bearer {agent_token}"))
                .body(Full::new(Bytes::from(
                    serde_json::to_vec(&ClaimJobRequest {
                        worker_id: "pg-http-worker".to_string(),
                    })
                    .unwrap(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(claim_http.status(), StatusCode::OK);
    let env: SignedJobEnvelope =
        serde_json::from_slice(&claim_http.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(env.job.commit_sha, "pgwhsha205");
    assert!(verify_job_envelope(&env, &job_signer.public_key_hex()).unwrap());

    // Complete via `/api/v1/jobs/complete`
    let comp_http = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base_url}/api/v1/jobs/complete"))
                .header(header::AUTHORIZATION, format!("Bearer {agent_token}"))
                .body(Full::new(Bytes::from(
                    serde_json::to_vec(&CompleteJobRequest {
                        job_id: env.job.job_id.clone(),
                        worker_id: "pg-http-worker".to_string(),
                        result_summary: None,
                    })
                    .unwrap(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(comp_http.status(), StatusCode::OK);
    let comp_val: CompleteJobResponse =
        serde_json::from_slice(&comp_http.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(comp_val.completed);

    // Verify `/api/v1/jobs` & `/api/v1/audit` reject anonymous requests (`401`) and read directly from PostgreSQL when authenticated!
    let unauth_jobs_http = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base_url}/api/v1/jobs"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_jobs_http.status(), StatusCode::UNAUTHORIZED);

    let jobs_http = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base_url}/api/v1/jobs"))
                .header(header::AUTHORIZATION, format!("Bearer {agent_token}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(jobs_http.status(), StatusCode::OK);
    let jobs_list: JobsListResponse =
        serde_json::from_slice(&jobs_http.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(jobs_list.jobs.len(), 3);

    let unauth_audit_http = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base_url}/api/v1/audit"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_audit_http.status(), StatusCode::UNAUTHORIZED);

    let audit_http = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base_url}/api/v1/audit"))
                .header(header::AUTHORIZATION, format!("Bearer {agent_token}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(audit_http.status(), StatusCode::OK);
    let audit_list: AuditListResponse =
        serde_json::from_slice(&audit_http.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(audit_list.entries.len(), 3);
    for entry in &audit_list.entries {
        assert!(verify_action_audit_entry(entry, &audit_pubkey).unwrap());
    }

    handle.shutdown().await;
}

// ===========================================================================
// Test 3: Hosted MCP RFC 9728 `/.well-known/oauth-protected-resource` +
//         `.with_bearer_validator(...)` alongside static CI tokens
// ===========================================================================

struct MinimalMcpOps;

impl MakefastOperations for MinimalMcpOps {
    fn fork_create(&self, spec: ForkSpec) -> Result<ForkHandle, ProtocolError> {
        Ok(ForkHandle {
            fork_id: spec.fork_id,
            created_at_utc: "2026-11-29T12:00:00Z".to_string(),
            source_dir: spec.source_dir,
            fork_dir: spec.target_root,
            backend_used: StorageBackendKind::ApfsClone,
            duration_ms: 4,
            physical_delta_bytes: 0,
            logical_bytes: 4096,
            db_port: spec.db_port,
            virtual_time_offset_sec: spec.virtual_time_offset_sec,
            network_sealed: true,
            egress_stub_endpoint: spec.egress_stub_endpoint,
            masking: None,
        })
    }

    fn fork_list(&self) -> Result<Vec<ForkHandle>, ProtocolError> {
        Ok(Vec::new())
    }

    fn fork_destroy(&self, _fork_id: &str) -> Result<bool, ProtocolError> {
        Ok(true)
    }

    fn plan_score(&self, _raw_plan_json: &str) -> Result<IacBlastRadiusReport, ProtocolError> {
        Ok(IacBlastRadiusReport {
            engine: "opentofu".to_string(),
            actions: ResourceActionCounts {
                create: 0,
                update: 0,
                replace: 0,
                delete: 0,
                no_op: 1,
            },
            destructive_resources: Vec::new(),
            iam_or_network_changes: Vec::new(),
            risk_floor: RiskLevel::Low,
            passed_policy: true,
        })
    }

    fn prove_evaluate(
        &self,
        bundle: ProofBundleInput,
    ) -> Result<(GateDecision, SignedAuditReceipt, String), ProtocolError> {
        let signer = ReceiptSigner::from_seed_bytes([0xAAu8; 32]);
        let decision = GateDecision {
            effective_mode: ApprovalMode::Auto,
            computed_risk: RiskLevel::Low,
            checks_passed: true,
            distinct_approver_satisfied: true,
            action: GateAction::AutoMergeAllowed,
            reasons: Vec::new(),
        };
        let receipt = sign_receipt(&signer, &bundle, decision.clone())?;
        Ok((decision, receipt, "<!-- makefast-proof -->".to_string()))
    }

    fn receipt_verify(
        &self,
        _receipt: &SignedAuditReceipt,
        _public_key_hex: &str,
    ) -> Result<bool, ProtocolError> {
        Ok(true)
    }
}

#[tokio::test]
async fn hosted_mcp_oauth_protected_resource_metadata_and_jwt_bearer_validator() {
    let p256_sign = P256SigningKey::from_bytes(&[0x44u8; 32].into()).unwrap();
    let p256_verify = *p256_sign.verifying_key();
    let jwks = Arc::new(JwkSet {
        keys: vec![JwkKey::from_p256_verifying_key(
            Some("mcp-oauth-k1".to_string()),
            &p256_verify,
        )],
    });

    let issuer = "https://auth.makefast.cloud";
    let resource = "https://mcp.makefast.cloud/mcp";
    let static_ci_token = "mf_ci_static_runner_tok_001";

    let jwks_for_validator = Arc::clone(&jwks);
    let validator: Arc<dyn Fn(&str) -> bool + Send + Sync> = Arc::new(move |tok: &str| {
        verify_jwt_with_jwks(tok, &jwks_for_validator, issuer, resource, 5).is_ok()
    });

    let mcp_server = Arc::new(
        McpServer::new(Arc::new(MinimalMcpOps))
            .with_bearer_token(static_ci_token)
            .with_oauth_resource_metadata(issuer, resource)
            .with_bearer_validator(validator),
    );

    let handle = mcp_server
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start hosted MCP server");
    let addr = handle.local_addr();
    let client: HyperClient<_, Full<Bytes>> =
        HyperClient::builder(TokioExecutor::new()).build_http();

    // 1. Unauthenticated discovery: `GET /.well-known/oauth-protected-resource` (RFC 9728)
    let meta_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "http://{addr}/.well-known/oauth-protected-resource"
                ))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(meta_resp.status(), StatusCode::OK);
    let meta_bytes = meta_resp.into_body().collect().await.unwrap().to_bytes();
    let meta: OAuthProtectedResourceMetadata =
        serde_json::from_slice(&meta_bytes).expect("RFC 9728 JSON");
    assert_eq!(meta.resource, resource);
    assert_eq!(meta.authorization_servers, vec![issuer.to_string()]);
    assert_eq!(meta.bearer_methods_supported, vec!["header".to_string()]);

    let ping_rpc = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "protocolVersion": MCP_PROTOCOL_VERSION }
    })
    .to_string();

    // 2. Valid ES256 OAuth JWT -> 200 OK
    let now = Utc::now().timestamp();
    let valid_oauth_jwt = mint_es256_oidc_jwt(
        &p256_sign,
        Some("mcp-oauth-k1"),
        &OidcTokenClaims {
            iss: issuer.to_string(),
            sub: "developer-77".to_string(),
            aud: json!(resource),
            exp: now + 300,
            iat: Some(now),
            nbf: None,
            email: Some("dev77@acme.io".to_string()),
            roles: vec!["mcp:invoke".to_string()],
        },
    )
    .unwrap();

    let jwt_resp = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("http://{addr}/mcp"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {valid_oauth_jwt}"))
                .body(Full::new(Bytes::from(ping_rpc.clone())))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(jwt_resp.status(), StatusCode::OK);

    // 3. Static CI token ALSO continues to work (`200 OK`) alongside OAuth JWT validator!
    let ci_resp = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("http://{addr}/mcp"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {static_ci_token}"))
                .body(Full::new(Bytes::from(ping_rpc.clone())))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ci_resp.status(), StatusCode::OK);

    // 4. Invalid / wrong-resource JWT -> 401 Unauthorized
    let wrong_aud_jwt = mint_es256_oidc_jwt(
        &p256_sign,
        Some("mcp-oauth-k1"),
        &OidcTokenClaims {
            iss: issuer.to_string(),
            sub: "developer-77".to_string(),
            aud: json!("https://wrong.resource.example"),
            exp: now + 300,
            iat: Some(now),
            nbf: None,
            email: None,
            roles: Vec::new(),
        },
    )
    .unwrap();

    let bad_resp = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("http://{addr}/mcp"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {wrong_aud_jwt}"))
                .body(Full::new(Bytes::from(ping_rpc)))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_resp.status(), StatusCode::UNAUTHORIZED);

    handle.shutdown().await;
}

#[tokio::test]
async fn prod_p1_send_sync_dual_oidc_mode_and_429_retry_backoff() {
    fn assert_send_sync<T: Send + Sync + 'static>() {}
    assert_send_sync::<GitHubAppCredentials>();
    assert_send_sync::<OidcJwksVerifier>();
    assert_send_sync::<PostgresControlStore>();
    assert_send_sync::<JwkKey>();
    assert_send_sync::<JwkSet>();
    assert_send_sync::<OAuthProtectedResourceMetadata>();

    // Verify 429 Too Many Requests retry over TLS 1.3 + `discovery_url_override` + dual OIDC mode
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_srv = Arc::clone(&attempts);

    let p256_sign = P256SigningKey::from_bytes(&[0x61u8; 32].into()).unwrap();
    let p256_verify = *p256_sign.verifying_key();
    let jwks = JwkSet {
        keys: vec![JwkKey::from_p256_verifying_key(
            Some("dual-es256".to_string()),
            &p256_verify,
        )],
    };
    let jwks_srv = jwks.clone();
    let iss_holder = Arc::new(Mutex::new(String::new()));
    let iss_srv = Arc::clone(&iss_holder);

    let tls_srv = spawn_tls13_https_server(move |method, pq, _headers, _body| {
        match (method.as_str(), pq.as_str()) {
            ("GET", "/custom-oidc/discovery") => {
                let iss = iss_srv.lock().unwrap().clone();
                (
                    StatusCode::OK,
                    json!({
                        "issuer": "https://enterprise-idp.acme.internal",
                        "jwks_uri": format!("{iss}/custom-oidc/jwks"),
                    }),
                )
            }
            ("GET", "/custom-oidc/jwks") => {
                (StatusCode::OK, serde_json::to_value(&jwks_srv).unwrap())
            }
            ("GET", "/repos/acme/api/issues/3/comments") => {
                let n = attempts_srv.fetch_add(1, Ordering::Relaxed);
                if n < 2 {
                    (
                        StatusCode::TOO_MANY_REQUESTS,
                        json!({ "message": "rate limited" }),
                    )
                } else {
                    (StatusCode::OK, json!([]))
                }
            }
            ("POST", "/repos/acme/api/issues/3/comments") => {
                (StatusCode::CREATED, json!({ "id": 303, "body": "ok" }))
            }
            _ => (StatusCode::NOT_FOUND, json!({})),
        }
    })
    .await;

    let origin = tls_srv.https_base_url();
    *iss_holder.lock().unwrap() = origin.clone();

    let gh = GitHubRestAdapter::new(&origin, "ghp_retry429_token", "makefast-test/1.0")
        .unwrap()
        .with_root_certificate_pem(tls_srv.ca_pem.as_bytes())
        .unwrap()
        .with_timeouts(Duration::from_secs(5), Duration::from_secs(10))
        .unwrap()
        .with_max_retries(3);

    let out = gh
        .upsert_pr_proof_comment("acme/api", 3, "<!-- makefast-proof-comment:v1 --> retry ok")
        .await
        .expect("429 retries must succeed");
    assert!(out.created);
    assert_eq!(attempts.load(Ordering::Relaxed), 3);

    // Dual mode on ControlPlaneServer: both live `OidcJwksVerifier` (with `discovery_url_override`)
    // AND static `OidcConfig::hs256` accepted on `/api/v1/audit`!
    let jwks_verifier = Arc::new(
        OidcJwksVerifier::new("https://enterprise-idp.acme.internal", "mf-dual-aud")
            .unwrap()
            .with_discovery_url_override(format!("{origin}/custom-oidc/discovery"))
            .with_root_certificate_pem(tls_srv.ca_pem.as_bytes())
            .unwrap(),
    );
    let hs_secret = b"static-fallback-hs256-secret-key".to_vec();
    let static_oidc = mf_control::OidcConfig::hs256(
        "https://enterprise-idp.acme.internal",
        "mf-dual-aud",
        hs_secret.clone(),
    );

    let cp = Arc::new(
        ControlPlaneServer::new(
            Arc::new(JobQueue::open_in_memory().unwrap()),
            Arc::new(StateStore::open_in_memory().unwrap()),
            Arc::new(ClusterJobSigner::from_seed_bytes([0x62u8; 32])),
            ControlPlaneConfig::default(),
        )
        .with_jwks_verifier(jwks_verifier)
        .with_oidc_config(static_oidc),
    );
    let cp_handle = cp
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let cp_addr = cp_handle.local_addr();
    let http_client: HyperClient<_, Full<Bytes>> =
        HyperClient::builder(TokioExecutor::new()).build_http();

    let now = Utc::now().timestamp();
    let claims = OidcTokenClaims {
        iss: "https://enterprise-idp.acme.internal".to_string(),
        sub: "dual-op".to_string(),
        aud: json!("mf-dual-aud"),
        exp: now + 300,
        iat: Some(now),
        nbf: None,
        email: None,
        roles: Vec::new(),
    };
    // Strict JWKS precedence on ControlPlaneServer: when `OidcJwksVerifier` is configured,
    // valid JWKS ES256 tokens succeed while HS256 tokens must NOT silently fall back!
    let es_tok = mint_es256_oidc_jwt(&p256_sign, Some("dual-es256"), &claims).unwrap();
    let hs_tok = mint_hs256_oidc_jwt(&hs_secret, &claims).unwrap();

    let ok_resp = http_client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("http://{cp_addr}/api/v1/audit"))
                .header(header::AUTHORIZATION, format!("Bearer {es_tok}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);

    let hs_resp = http_client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("http://{cp_addr}/api/v1/audit"))
                .header(header::AUTHORIZATION, format!("Bearer {hs_tok}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        hs_resp.status(),
        StatusCode::UNAUTHORIZED,
        "JWKS verifier must never silently fall back to HS256"
    );

    cp_handle.shutdown().await;
}

#[tokio::test]
async fn postgres_tls13_sslrequest_wire_protocol_and_cleartext_downgrade_guard() {
    let _ = rustls::crypto::ring::default_provider().install_default();

    // 1. Remote non-loopback `connect_notls` & `sslmode=disable` without opt-in must be rejected
    assert!(
        PostgresControlStore::connect_notls("postgres://mf:secret@db.prod.internal:5432/makefast")
            .await
            .is_err(),
        "connect_notls must refuse non-loopback PostgreSQL hosts"
    );
    assert!(
        PostgresControlStore::connect(
            "postgres://mf:secret@db.prod.internal:5432/makefast?sslmode=disable",
            None,
            false
        )
        .await
        .is_err(),
        "connect(..., allow_insecure_notls=false) must refuse remote sslmode=disable"
    );

    // 2. `connect_tls` against a cleartext-only (`SSLRequest` -> `'N'`) server must fail (`SslMode::Require`)
    let notls_srv = spawn_mock_pg_v3_server().await;
    assert!(
        PostgresControlStore::connect_tls(&notls_srv.postgres_url(), None)
            .await
            .is_err(),
        "connect_tls must reject server downgrading SSLRequest to 'N'"
    );

    // 3. Spawn real TLS 1.3 PostgreSQL wire server (`SSLRequest` -> `'S'` -> TLS 1.3 -> PG v3)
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
    leaf_params.is_ca = rcgen::IsCa::NoCa;
    leaf_params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    let leaf_key = rcgen::KeyPair::generate().unwrap();
    let leaf_cert = leaf_params.signed_by(&leaf_key, &ca_cert, &ca_key).unwrap();

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server_cfg = rustls::ServerConfig::builder_with_provider(provider)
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
    let acceptor = TlsAcceptor::from(Arc::new(server_cfg));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pg_tls_port = listener.local_addr().unwrap().port();
    let tls13_count = Arc::new(AtomicUsize::new(0));
    let tls13_srv = Arc::clone(&tls13_count);
    let db = Arc::new(Mutex::new(PgMockDatabase::default()));
    let db_srv = Arc::clone(&db);
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                accepted = listener.accept() => {
                    let Ok((tcp, _)) = accepted else { break; };
                    let _ = tcp.set_nodelay(true);
                    let acc = acceptor.clone();
                    let cnt = Arc::clone(&tls13_srv);
                    let db_c = Arc::clone(&db_srv);
                    tokio::spawn(async move {
                        handle_pg_tls13_wire_connection(tcp, acc, cnt, db_c).await;
                    });
                }
            }
        }
    });

    let pg_tls_url = format!("postgres://mf:secret@localhost:{pg_tls_port}/makefast");
    let pg_store = PostgresControlStore::connect(&pg_tls_url, Some(ca_pem.as_bytes()), false)
        .await
        .expect("connect over TLS 1.3 PostgreSQL SSLRequest");
    pg_store.ensure_schema().await.expect("DDL over TLS 1.3");

    let job = mf_protocol::ControlJob {
        job_id: "job-pg-tls13-1".to_string(),
        kind: mf_protocol::JobKind::PrProof,
        status: mf_protocol::JobStatus::Pending,
        repo: "acme/payments".to_string(),
        pr_number: Some(88),
        commit_sha: "deadbeef88".to_string(),
        payload_json: json!({ "tls": "1.3" }).to_string(),
        worker_id: None,
        created_at_utc: "2026-11-29T17:00:00Z".to_string(),
        updated_at_utc: "2026-11-29T17:00:00Z".to_string(),
        attempts: 0,
        last_error: None,
    };
    assert!(pg_store.enqueue_job(&job).await.unwrap());
    let claimed = pg_store
        .claim_next_job("tls13-worker")
        .await
        .unwrap()
        .expect("claim job over TLS 1.3");
    assert_eq!(claimed.job_id, "job-pg-tls13-1");
    assert_eq!(tls13_count.load(Ordering::Relaxed), 1);

    let _ = stop_tx.send(());
}
