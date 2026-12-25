use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use bytes::Bytes;
use chrono::Utc;
use fw_control::{
    compute_github_signature, mint_eddsa_oidc_jwt, sign_job_envelope, url_requests_sslmode_disable,
    verify_action_audit_chain, verify_job_envelope_at, verify_jwt_with_jwks, ActionAuditStore,
    AuditSurface, ClaimJobRequest, ClusterJobSigner, CompleteJobRequest, ControlPlaneConfig,
    ControlPlaneServer, JobQueue, JwkKey, JwkSet, OidcConfig, OidcJwksVerifier, OidcTokenClaims,
    SignedJobEnvelope,
};
use fw_forge_mcp::StateStore;
use fw_gate::{evaluate_gate, sign_receipt, verify_receipt, ReceiptSigner};
use fw_protocol::{
    DsseEnvelope, DsseSignature, ExternalCheckSignal, ForgewayConfig, JobKind, ProofBundleInput,
    RiskLevel, SignedAuditReceipt,
};
use http::{header, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};

#[tokio::test]
async fn sec_c8_oidc_protects_all_api_routes_and_non_loopback_requires_auth() {
    let queue = Arc::new(JobQueue::open_in_memory().unwrap());
    let state_store = Arc::new(StateStore::open_in_memory().unwrap());
    let job_signer = Arc::new(ClusterJobSigner::generate());
    let idp_signer = ReceiptSigner::generate();

    // 1. Non-loopback bind without auth MUST be rejected before listening!
    let unauth_server = Arc::new(ControlPlaneServer::new(
        Arc::clone(&queue),
        Arc::clone(&state_store),
        Arc::clone(&job_signer),
        ControlPlaneConfig::default(),
    ));
    let bind_err = unauth_server
        .start_http_server("0.0.0.0:0".parse().unwrap())
        .await
        .expect_err("non-loopback bind without auth must be rejected");
    assert!(bind_err.to_string().contains("non-loopback"));

    // 2. When OIDC is configured, ALL /api/* endpoints MUST return 401 without valid JWT
    //    and 200 with a valid JWT; /healthz and /readyz remain public 200 OK.
    let oidc_cfg = OidcConfig::eddsa(
        "https://idp.acme.test",
        "forgeway-cp",
        idp_signer.public_key_hex(),
    );
    let server = Arc::new(
        ControlPlaneServer::new(
            Arc::clone(&queue),
            Arc::clone(&state_store),
            Arc::clone(&job_signer),
            ControlPlaneConfig {
                webhook_secret: Some(b"wh-sec".to_vec()),
                agent_bearer_token: Some("agent-tok".to_string()),
            },
        )
        .with_oidc_config(oidc_cfg),
    );
    let handle = Arc::clone(&server)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let base = format!("http://{}", handle.local_addr());
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();

    for public_path in ["/healthz", "/readyz"] {
        let resp = client
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!("{base}{public_path}"))
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "{public_path} must remain public 200 OK"
        );
    }

    let protected_routes = [
        "/api/v1/jobs",
        "/api/v1/state",
        "/api/snapshot",
        "/api/extended-snapshot",
        "/api/v1/events?once=1",
        "/api/v1/audit",
    ];
    for route in protected_routes {
        let unauth_resp = client
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!("{base}{route}"))
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            unauth_resp.status(),
            StatusCode::UNAUTHORIZED,
            "unauthenticated GET {route} must return 401 when OIDC is configured"
        );
    }

    let now = Utc::now().timestamp();
    let jwt = mint_eddsa_oidc_jwt(
        &idp_signer,
        &OidcTokenClaims {
            iss: "https://idp.acme.test".to_string(),
            sub: "operator@acme.test".to_string(),
            aud: json!("forgeway-cp"),
            exp: now + 300,
            iat: Some(now),
            nbf: Some(now - 5),
            email: Some("operator@acme.test".to_string()),
            roles: vec!["admin".to_string()],
        },
    )
    .unwrap();

    for route in protected_routes {
        let ok_resp = client
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!("{base}{route}"))
                    .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            ok_resp.status(),
            StatusCode::OK,
            "authenticated GET {route} must return 200 OK"
        );
    }

    handle.shutdown().await;

    // 3. Loopback with allow_unauthenticated_loopback(false) enforces agent bearer token on /api/*
    let locked_loopback = Arc::new(
        ControlPlaneServer::new(
            Arc::clone(&queue),
            Arc::clone(&state_store),
            Arc::clone(&job_signer),
            ControlPlaneConfig {
                webhook_secret: None,
                agent_bearer_token: Some("loopback-secret".to_string()),
            },
        )
        .with_allow_unauthenticated_loopback(false),
    );
    let h2 = locked_loopback
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let base2 = format!("http://{}", h2.local_addr());
    let r_no = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base2}/api/v1/jobs"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_no.status(), StatusCode::UNAUTHORIZED);
    let r_yes = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base2}/api/v1/jobs"))
                .header(header::AUTHORIZATION, "Bearer loopback-secret")
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_yes.status(), StatusCode::OK);
    h2.shutdown().await;
}

#[test]
fn h1_oidc_url_ssrf_https_and_rsa_modulus_caps() {
    // Non-loopback http:// rejected
    assert!(OidcJwksVerifier::new("http://idp.example.com", "aud").is_err());
    // Private / cloud metadata IPs & hostnames rejected
    assert!(OidcJwksVerifier::new("https://169.254.169.254", "aud").is_err());
    assert!(OidcJwksVerifier::new("https://10.0.0.5", "aud").is_err());
    assert!(OidcJwksVerifier::new("https://metadata.google.internal", "aud").is_err());
    // Valid HTTPS issuer accepted
    assert!(OidcJwksVerifier::new("https://idp.example.com", "aud").is_ok());

    // Oversized RSA modulus (> 8192 bits = > 1024 bytes) rejected cleanly before expensive BigUint ops
    let huge_n = vec![0xffu8; 1025];
    let oversized_jwk = JwkKey {
        kty: "RSA".to_string(),
        kid: Some("huge-rsa".to_string()),
        alg: Some("RS256".to_string()),
        key_use: Some("sig".to_string()),
        crv: None,
        n: Some(URL_SAFE_NO_PAD.encode(&huge_n)),
        e: Some(URL_SAFE_NO_PAD.encode([1u8, 0, 1])),
        x: None,
        y: None,
    };
    let jwks = JwkSet {
        keys: vec![oversized_jwk],
    };
    let header_b64 = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256","kid":"huge-rsa","typ":"JWT"}"#);
    let payload_b64 = URL_SAFE_NO_PAD
        .encode(r#"{"iss":"https://idp.example.com","sub":"u","aud":"aud","exp":9999999999}"#);
    let sig_b64 = URL_SAFE_NO_PAD.encode(vec![0xaa; 256]);
    let token = format!("{header_b64}.{payload_b64}.{sig_b64}");
    let err = verify_jwt_with_jwks(&token, &jwks, "https://idp.example.com", "aud", 0)
        .expect_err("RSA modulus > 8192 bits must be rejected");
    assert!(err.to_string().contains("8192"));
}

#[test]
fn sec_c10_and_new08_dsse_domain_separation_and_envelope_freshness() {
    let queue = JobQueue::open_in_memory().unwrap();
    queue
        .enqueue(JobKind::PrProof, "acme/payments", Some(7), "sha777", "{}")
        .unwrap();
    let job = queue.claim_next("worker-1").unwrap().unwrap();
    let signer = ClusterJobSigner::generate();
    let env = sign_job_envelope(&signer, job).unwrap();

    // 1. Freshness window enforcement (15 min = 900s)
    let issued_dt = chrono::DateTime::parse_from_rfc3339(&env.issued_at_utc)
        .unwrap()
        .with_timezone(&Utc);
    assert!(verify_job_envelope_at(
        &env,
        &signer.public_key_hex(),
        issued_dt + chrono::Duration::seconds(60),
        900
    )
    .unwrap());
    assert!(
        !verify_job_envelope_at(
            &env,
            &signer.public_key_hex(),
            issued_dt + chrono::Duration::seconds(901),
            900
        )
        .unwrap(),
        "stale envelope past 15-minute window must be rejected"
    );
    assert!(
        !verify_job_envelope_at(
            &env,
            &signer.public_key_hex(),
            issued_dt - chrono::Duration::seconds(120),
            900
        )
        .unwrap(),
        "far-future envelope must be rejected"
    );

    // 2. Cross-domain confusion: SignedJobEnvelope can NEVER verify as a SignedAuditReceipt!
    let sig_b64 =
        base64::engine::general_purpose::STANDARD.encode(hex::decode(&env.signature_hex).unwrap());
    let env_payload_bytes = serde_json::to_vec(&env.job).unwrap();
    let fake_receipt = SignedAuditReceipt {
        receipt_id: "rcpt-confused".to_string(),
        created_at_utc: env.issued_at_utc.clone(),
        statement_sha256: fw_protocol::sha256_hex(&env_payload_bytes),
        compliance_controls: Vec::new(),
        decision: evaluate_gate(
            &ForgewayConfig::named("payments"),
            &ProofBundleInput {
                repo: "acme/payments".to_string(),
                pr_number: Some(7),
                base_commit: "main".to_string(),
                candidate_commit: "sha777".to_string(),
                change_category: None,
                environment: None,
                triggering_actor: "a".to_string(),
                approving_actor: None,
                tri_fork: None,
                browser: None,
                iac: None,
                sql_lint: None,
                external_signals: Vec::new(),
            },
        ),
        envelope: DsseEnvelope {
            payload_type: "application/vnd.in-toto+json".to_string(),
            payload_base64: base64::engine::general_purpose::STANDARD.encode(&env_payload_bytes),
            signatures: vec![DsseSignature {
                keyid: env.key_id.clone(),
                sig_base64: sig_b64,
            }],
        },
    };
    assert!(
        !verify_receipt(&fake_receipt, &signer.public_key_hex()).unwrap(),
        "SignedJobEnvelope must never verify as a SignedAuditReceipt"
    );
}

#[tokio::test]
async fn h3_complete_job_verifies_receipt_signature_and_repo_commit_binding() {
    let queue = Arc::new(JobQueue::open_in_memory().unwrap());
    let state_store = Arc::new(StateStore::open_in_memory().unwrap());
    let job_signer = Arc::new(ClusterJobSigner::generate());
    let trusted_worker_signer = ReceiptSigner::generate();
    let untrusted_signer = ReceiptSigner::generate();
    let bearer = "worker-sec-tok";

    let server = Arc::new(
        ControlPlaneServer::new(
            Arc::clone(&queue),
            Arc::clone(&state_store),
            Arc::clone(&job_signer),
            ControlPlaneConfig {
                webhook_secret: None,
                agent_bearer_token: Some(bearer.to_string()),
            },
        )
        .with_trusted_receipt_pubkey(trusted_worker_signer.public_key_hex()),
    );
    let handle = Arc::clone(&server)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let base = format!("http://{}", handle.local_addr());
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();

    queue
        .enqueue(
            JobKind::PrProof,
            "acme/payments",
            Some(10),
            "commit10",
            "{}",
        )
        .unwrap();

    // Claim job
    let claim_resp = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base}/api/v1/jobs/claim"))
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Full::new(Bytes::from(
                    serde_json::to_vec(&ClaimJobRequest {
                        worker_id: "w1".to_string(),
                    })
                    .unwrap(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(claim_resp.status(), StatusCode::OK);
    let env: SignedJobEnvelope =
        serde_json::from_slice(&claim_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();

    let mk_receipt = |signer: &ReceiptSigner, repo: &str, commit: &str| {
        let bundle = ProofBundleInput {
            repo: repo.to_string(),
            pr_number: Some(10),
            base_commit: "main".to_string(),
            candidate_commit: commit.to_string(),
            change_category: None,
            environment: None,
            triggering_actor: "dev".to_string(),
            approving_actor: Some("rev".to_string()),
            tri_fork: None,
            browser: None,
            iac: None,
            sql_lint: None,
            external_signals: vec![ExternalCheckSignal {
                source: "ci-tests".to_string(),
                passed: true,
                raised_risk: Some(RiskLevel::Low),
                summary: "ok".to_string(),
            }],
        };
        let dec = evaluate_gate(&ForgewayConfig::named("payments"), &bundle);
        sign_receipt(signer, &bundle, dec).unwrap()
    };

    // 1. Receipt signed by UNTRUSTED key -> 400 Bad Request
    let bad_key_rcpt = mk_receipt(&untrusted_signer, "acme/payments", "commit10");
    let r1 = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base}/api/v1/jobs/complete"))
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Full::new(Bytes::from(
                    serde_json::to_vec(&CompleteJobRequest {
                        job_id: env.job.job_id.clone(),
                        worker_id: "w1".to_string(),
                        result_summary: Some(json!({ "receipt": bad_key_rcpt })),
                    })
                    .unwrap(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::BAD_REQUEST);

    // 2. Receipt signed by TRUSTED key but for WRONG commit -> 400 Bad Request
    let wrong_commit_rcpt = mk_receipt(&trusted_worker_signer, "acme/payments", "wrong-sha");
    let r2 = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base}/api/v1/jobs/complete"))
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Full::new(Bytes::from(
                    serde_json::to_vec(&CompleteJobRequest {
                        job_id: env.job.job_id.clone(),
                        worker_id: "w1".to_string(),
                        result_summary: Some(json!({ "receipt": wrong_commit_rcpt })),
                    })
                    .unwrap(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::BAD_REQUEST);

    // 3. Receipt signed by TRUSTED key for MATCHING repo/commit -> 200 OK & persisted!
    let valid_rcpt = mk_receipt(&trusted_worker_signer, "acme/payments", "commit10");
    let r3 = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base}/api/v1/jobs/complete"))
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Full::new(Bytes::from(
                    serde_json::to_vec(&CompleteJobRequest {
                        job_id: env.job.job_id.clone(),
                        worker_id: "w1".to_string(),
                        result_summary: Some(json!({ "receipt": valid_rcpt })),
                    })
                    .unwrap(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::OK);
    assert_eq!(state_store.list_receipts(10).unwrap().len(), 1);

    handle.shutdown().await;
}

#[tokio::test]
async fn h6_hash_chained_audit_store_m4_sqlite_webhook_dedup_and_rel_c4_sslmode_parsing() {
    // 1. REL-C4: password containing `sslmode=disable` must NOT disable TLS!
    assert!(!url_requests_sslmode_disable(
        "postgres://user:sslmode=disable@db.prod.internal:5432/forgeway"
    ));
    assert!(url_requests_sslmode_disable(
        "postgres://user:pw@127.0.0.1:5432/forgeway?sslmode=disable"
    ));

    // 2. H-6: Hash-chained ActionAuditStore detects middle-entry deletion
    let audit = ActionAuditStore::open_in_memory().unwrap();
    let signer = ReceiptSigner::generate();
    let e1 = audit
        .record_signed_action(
            &signer,
            AuditSurface::ControlPlane,
            "a",
            "act1",
            "t1",
            true,
            &json!({}),
        )
        .unwrap();
    let e2 = audit
        .record_signed_action(
            &signer,
            AuditSurface::ControlPlane,
            "a",
            "act2",
            "t2",
            true,
            &json!({}),
        )
        .unwrap();
    let e3 = audit
        .record_signed_action(
            &signer,
            AuditSurface::ControlPlane,
            "a",
            "act3",
            "t3",
            true,
            &json!({}),
        )
        .unwrap();
    assert!(e1.prev_entry_sha256.is_none());
    assert_eq!(
        e2.prev_entry_sha256.as_deref(),
        Some(e1.payload_sha256.as_str())
    );
    assert_eq!(
        e3.prev_entry_sha256.as_deref(),
        Some(e2.payload_sha256.as_str())
    );
    assert!(audit.verify_chain(&signer.public_key_hex()).unwrap());
    // Dropping e2 breaks verify_action_audit_chain!
    assert!(!verify_action_audit_chain(&[e1, e3], &signer.public_key_hex()).unwrap());

    // 3. M-4: SQLite webhook delivery deduplication via X-GitHub-Delivery
    let queue = Arc::new(JobQueue::open_in_memory().unwrap());
    let state_store = Arc::new(StateStore::open_in_memory().unwrap());
    let job_signer = Arc::new(ClusterJobSigner::generate());
    let secret = b"sqlite-wh-secret".to_vec();
    let server = Arc::new(
        ControlPlaneServer::new(
            Arc::clone(&queue),
            state_store,
            job_signer,
            ControlPlaneConfig {
                webhook_secret: Some(secret.clone()),
                agent_bearer_token: None,
            },
        )
        .with_lease_reaper(Duration::from_secs(60), 300),
    );
    let handle = Arc::clone(&server)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let base = format!("http://{}", handle.local_addr());
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();

    let body = json!({
        "action": "opened",
        "number": 99,
        "repository": { "full_name": "acme/dedup" },
        "pull_request": { "head": { "sha": "sha99" } }
    })
    .to_string();
    let sig = compute_github_signature(&secret, body.as_bytes());

    let r1 = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base}/webhooks/github"))
                .header("X-GitHub-Event", "pull_request")
                .header("X-GitHub-Delivery", "sqlite-delivery-uuid-99")
                .header("X-Hub-Signature-256", &sig)
                .body(Full::new(Bytes::from(body.clone())))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::ACCEPTED);

    let r2 = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base}/webhooks/github"))
                .header("X-GitHub-Event", "pull_request")
                .header("X-GitHub-Delivery", "sqlite-delivery-uuid-99")
                .header("X-Hub-Signature-256", &sig)
                .body(Full::new(Bytes::from(body)))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    let dup_val: Value =
        serde_json::from_slice(&r2.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(dup_val["duplicate"], true);
    assert_eq!(queue.list_jobs(10).unwrap().len(), 1);

    handle.shutdown().await;
}
