//! Integration tests for Subsystem 6 (`mf-control`):
//! - `GET /openapi.json` (`OpenAPI 3.1.0`)
//! - `EdDSA` & `HS256` OIDC JWT minting, verification, `alg: none` & algorithm-confusion defenses
//! - `ActionAuditStore` SQLite WAL persistence, Ed25519 signing/tamper rejection, and live `/api/v1/audit`

use std::net::SocketAddr;
use std::sync::Arc;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use bytes::Bytes;
use chrono::Utc;
use http::{header, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use mf_control::{
    build_openapi_v3_1_spec, compute_github_signature, mint_eddsa_oidc_jwt, mint_hs256_oidc_jwt,
    verify_action_audit_entry, verify_oidc_jwt, ActionAuditStore, AuditListResponse, AuditSurface,
    ClaimJobRequest, ClusterJobSigner, CompleteJobRequest, ControlPlaneConfig, ControlPlaneServer,
    JobQueue, OidcConfig, OidcTokenClaims, SignedJobEnvelope,
};
use mf_forge_mcp::StateStore;
use mf_gate::ReceiptSigner;
use serde_json::{json, Value};

#[test]
fn action_audit_store_wal_ed25519_signatures_and_tamper_rejection() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("audit/actions.db");
    let store = ActionAuditStore::open(&db_path).expect("open audit store");
    assert_eq!(store.journal_mode().expect("journal mode"), "wal");

    let signer = ReceiptSigner::from_seed_bytes([0x33u8; 32]);
    let other_signer = ReceiptSigner::from_seed_bytes([0x44u8; 32]);
    let pubkey_hex = signer.public_key_hex();

    let surfaces = [
        (AuditSurface::Cli, "cli-user", "fork.create", "fork-1"),
        (AuditSurface::Console, "sre@acme.io", "alarm.ack", "alm-1"),
        (
            AuditSurface::ControlPlane,
            "github-webhook",
            "webhook.github",
            "acme/api",
        ),
        (AuditSurface::Mcp, "ci-bot", "policy_eval", "prod-rules"),
        (AuditSurface::Slack, "@alice", "pr.approve", "acme/api#42"),
    ];

    for (surface, actor, action, target) in surfaces {
        let entry = store
            .record_signed_action(
                &signer,
                surface,
                actor,
                action,
                target,
                true,
                &json!({ "surface": format!("{surface:?}"), "ok": true }),
            )
            .expect("record signed action");
        assert!(verify_action_audit_entry(&entry, &pubkey_hex).expect("valid signature"));
    }

    // Reopen from disk to prove SQLite WAL durability
    drop(store);
    let reopened = ActionAuditStore::open(&db_path).expect("reopen audit store");
    let listed = reopened.list_entries(10).expect("list entries");
    assert_eq!(listed.len(), 5);
    assert_eq!(listed[0].surface, AuditSurface::Slack);
    assert_eq!(listed[4].surface, AuditSurface::Cli);

    let valid = &listed[0];
    assert!(verify_action_audit_entry(valid, &pubkey_hex).unwrap());
    assert!(
        !verify_action_audit_entry(valid, &other_signer.public_key_hex()).unwrap(),
        "wrong Ed25519 key must be rejected"
    );

    // Tamper actor
    let mut t_actor = valid.clone();
    t_actor.actor = "mallory".to_string();
    assert!(!verify_action_audit_entry(&t_actor, &pubkey_hex).unwrap());

    // Tamper action
    let mut t_action = valid.clone();
    t_action.action = "pr.auto_merge".to_string();
    assert!(!verify_action_audit_entry(&t_action, &pubkey_hex).unwrap());

    // Tamper target
    let mut t_target = valid.clone();
    t_target.target = "acme/prod#999".to_string();
    assert!(!verify_action_audit_entry(&t_target, &pubkey_hex).unwrap());

    // Tamper allowed boolean
    let mut t_allowed = valid.clone();
    t_allowed.allowed = false;
    assert!(!verify_action_audit_entry(&t_allowed, &pubkey_hex).unwrap());

    // Tamper surface
    let mut t_surface = valid.clone();
    t_surface.surface = AuditSurface::Cli;
    assert!(!verify_action_audit_entry(&t_surface, &pubkey_hex).unwrap());

    // Tamper detail_json
    let mut t_detail = valid.clone();
    t_detail.detail_json = r#"{"forged":true}"#.to_string();
    assert!(!verify_action_audit_entry(&t_detail, &pubkey_hex).unwrap());

    // Tamper payload_sha256
    let mut t_sha = valid.clone();
    t_sha.payload_sha256 = "0".repeat(64);
    assert!(!verify_action_audit_entry(&t_sha, &pubkey_hex).unwrap());

    // Tamper signature_hex
    let mut t_sig = valid.clone();
    t_sig.signature_hex = "00".repeat(64);
    assert!(!verify_action_audit_entry(&t_sig, &pubkey_hex).unwrap());

    // Malformed public key hex returns Err
    assert!(verify_action_audit_entry(valid, "not-valid-hex").is_err());
    assert!(verify_action_audit_entry(valid, "abcd").is_err());
}

#[test]
fn oidc_jwt_eddsa_and_hs256_unit_verification_and_confusion_rejection() {
    let idp_signer = ReceiptSigner::from_seed_bytes([0x55u8; 32]);
    let now = Utc::now().timestamp();

    let eddsa_cfg = OidcConfig::eddsa(
        "https://idp.acme.internal",
        "makefast-control-plane",
        idp_signer.public_key_hex(),
    );

    // Array audience + email + roles
    let valid_claims = OidcTokenClaims {
        iss: "https://idp.acme.internal".to_string(),
        sub: "user-123".to_string(),
        aud: json!(["other-service", "makefast-control-plane"]),
        exp: now + 600,
        iat: Some(now),
        nbf: Some(now - 5),
        email: Some("alice@acme.internal".to_string()),
        roles: vec!["platform-admin".to_string(), "oncall".to_string()],
    };
    let jwt = mint_eddsa_oidc_jwt(&idp_signer, &valid_claims).expect("mint eddsa");
    let principal = verify_oidc_jwt(&jwt, &eddsa_cfg).expect("verify valid eddsa");
    assert_eq!(principal.subject, "user-123");
    assert_eq!(principal.email.as_deref(), Some("alice@acme.internal"));
    assert_eq!(principal.roles, vec!["platform-admin", "oncall"]);
    assert_eq!(principal.issuer, "https://idp.acme.internal");

    // HS256 valid & algorithm confusion rejected against EdDSA config
    let hs_secret = b"super-secret-oidc-hmac-key-32bytes!";
    let hs_cfg = OidcConfig::hs256(
        "https://idp.acme.internal",
        "makefast-control-plane",
        hs_secret.to_vec(),
    );
    let hs_jwt = mint_hs256_oidc_jwt(hs_secret, &valid_claims).expect("mint hs256");
    let hs_principal = verify_oidc_jwt(&hs_jwt, &hs_cfg).expect("verify valid hs256");
    assert_eq!(hs_principal.subject, "user-123");

    // Algorithm confusion attack: sign HS256 using the Ed25519 public key hex as HMAC key!
    let confused_jwt =
        mint_hs256_oidc_jwt(idp_signer.public_key_hex().as_bytes(), &valid_claims).unwrap();
    assert!(
        verify_oidc_jwt(&confused_jwt, &eddsa_cfg).is_err(),
        "HS256 token must be rejected when server expects EdDSA"
    );
    assert!(
        verify_oidc_jwt(&jwt, &hs_cfg).is_err(),
        "EdDSA token must be rejected when server expects HS256"
    );

    // Future nbf rejected
    let mut future_nbf = valid_claims.clone();
    future_nbf.nbf = Some(now + 3600);
    let nbf_jwt = mint_eddsa_oidc_jwt(&idp_signer, &future_nbf).unwrap();
    assert!(verify_oidc_jwt(&nbf_jwt, &eddsa_cfg).is_err());
}

#[tokio::test]
async fn live_control_plane_openapi_3_1_oidc_jwt_auth_and_signed_audit_log() {
    let queue = Arc::new(JobQueue::open_in_memory().expect("queue"));
    let state_store = Arc::new(StateStore::open_in_memory().expect("state store"));
    let job_signer = Arc::new(ClusterJobSigner::from_seed_bytes([0x66u8; 32]));
    let audit_signer = ReceiptSigner::from_seed_bytes([0x77u8; 32]);
    let audit_pubkey = audit_signer.public_key_hex();
    let idp_signer = ReceiptSigner::from_seed_bytes([0x88u8; 32]);
    let wrong_idp_signer = ReceiptSigner::from_seed_bytes([0x99u8; 32]);

    let audit_store = Arc::new(ActionAuditStore::open_in_memory().expect("audit store"));
    let webhook_secret = b"whsec_s6_secret".to_vec();
    let agent_token = "agent-bearer-s6".to_string();

    let oidc_cfg = OidcConfig::eddsa(
        "https://auth.makefast.internal",
        "makefast-api",
        idp_signer.public_key_hex(),
    );

    let server = Arc::new(
        ControlPlaneServer::new(
            Arc::clone(&queue),
            Arc::clone(&state_store),
            Arc::clone(&job_signer),
            ControlPlaneConfig {
                webhook_secret: Some(webhook_secret.clone()),
                agent_bearer_token: Some(agent_token.clone()),
            },
        )
        .with_oidc_config(oidc_cfg)
        .with_audit_store(Arc::clone(&audit_store), audit_signer),
    );

    let bind_addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let handle = Arc::clone(&server)
        .start_http_server(bind_addr)
        .await
        .expect("start control plane server");
    let base_url = format!("http://{}", handle.local_addr());
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();

    // 1. GET /openapi.json -> OpenAPI 3.1.0 with all 9 required endpoints
    let openapi_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base_url}/openapi.json"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(openapi_resp.status(), StatusCode::OK);
    let openapi_bytes = openapi_resp.into_body().collect().await.unwrap().to_bytes();
    let spec: Value = serde_json::from_slice(&openapi_bytes).expect("valid openapi json");
    assert_eq!(spec["openapi"], "3.1.0");
    assert_eq!(spec, build_openapi_v3_1_spec());

    let paths = spec["paths"].as_object().expect("paths object");
    for required_path in [
        "/healthz",
        "/openapi.json",
        "/webhooks/github",
        "/api/v1/jobs",
        "/api/v1/jobs/claim",
        "/api/v1/jobs/complete",
        "/api/v1/state",
        "/api/v1/events",
        "/api/v1/audit",
    ] {
        assert!(
            paths.contains_key(required_path),
            "OpenAPI 3.1.0 paths missing {required_path}"
        );
    }

    // 2. Trigger webhook.github, job.claim, and job.complete so they auto-record into ActionAuditStore
    let pr_payload = json!({
        "action": "opened",
        "number": 51,
        "repository": { "full_name": "acme/ledger" },
        "pull_request": { "head": { "sha": "sha51abc" } }
    })
    .to_string();
    let gh_sig = compute_github_signature(&webhook_secret, pr_payload.as_bytes());
    let wh_resp = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base_url}/webhooks/github"))
                .header("X-GitHub-Event", "pull_request")
                .header("X-Hub-Signature-256", gh_sig)
                .body(Full::new(Bytes::from(pr_payload)))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(wh_resp.status(), StatusCode::ACCEPTED);

    let claim_resp = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base_url}/api/v1/jobs/claim"))
                .header(header::AUTHORIZATION, format!("Bearer {agent_token}"))
                .body(Full::new(Bytes::from(
                    serde_json::to_vec(&ClaimJobRequest {
                        worker_id: "vpc-worker-s6".to_string(),
                    })
                    .unwrap(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(claim_resp.status(), StatusCode::OK);
    let claimed_env: SignedJobEnvelope = serde_json::from_slice(
        &claim_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();

    let complete_resp = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base_url}/api/v1/jobs/complete"))
                .header(header::AUTHORIZATION, format!("Bearer {agent_token}"))
                .body(Full::new(Bytes::from(
                    serde_json::to_vec(&CompleteJobRequest {
                        job_id: claimed_env.job.job_id.clone(),
                        worker_id: "vpc-worker-s6".to_string(),
                    })
                    .unwrap(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(complete_resp.status(), StatusCode::OK);

    // 3. Test OIDC JWT rejection cases on GET /api/v1/audit (must all return 401 Unauthorized)
    let now = Utc::now().timestamp();
    let base_claims = OidcTokenClaims {
        iss: "https://auth.makefast.internal".to_string(),
        sub: "sec-auditor-1".to_string(),
        aud: json!("makefast-api"),
        exp: now + 300,
        iat: Some(now),
        nbf: None,
        email: Some("auditor@makefast.internal".to_string()),
        roles: vec!["auditor".to_string()],
    };

    // 3a. Missing Authorization header -> 401
    let no_auth_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base_url}/api/v1/audit"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(no_auth_resp.status(), StatusCode::UNAUTHORIZED);

    // 3b. Expired JWT -> 401
    let mut expired_claims = base_claims.clone();
    expired_claims.exp = now - 60;
    let expired_jwt = mint_eddsa_oidc_jwt(&idp_signer, &expired_claims).unwrap();

    // 3c. Wrong audience JWT -> 401
    let mut wrong_aud_claims = base_claims.clone();
    wrong_aud_claims.aud = json!("wrong-audience");
    let wrong_aud_jwt = mint_eddsa_oidc_jwt(&idp_signer, &wrong_aud_claims).unwrap();

    // 3d. Wrong issuer JWT -> 401
    let mut wrong_iss_claims = base_claims.clone();
    wrong_iss_claims.iss = "https://evil-idp.example".to_string();
    let wrong_iss_jwt = mint_eddsa_oidc_jwt(&idp_signer, &wrong_iss_claims).unwrap();

    // 3e. `alg: none` JWT (both empty and non-empty 3rd segment) -> 401
    let none_hdr = URL_SAFE_NO_PAD.encode(br#"{"alg":"none","typ":"JWT"}"#);
    let none_pay = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&base_claims).unwrap());
    let alg_none_empty = format!("{none_hdr}.{none_pay}.");
    let alg_none_sig = format!("{none_hdr}.{none_pay}.fakesig");

    // 3f. Signed by wrong Ed25519 key -> 401
    let wrong_key_jwt = mint_eddsa_oidc_jwt(&wrong_idp_signer, &base_claims).unwrap();

    // 3g. Valid token with tampered signature -> 401
    let valid_jwt = mint_eddsa_oidc_jwt(&idp_signer, &base_claims).unwrap();
    let mut segs: Vec<&str> = valid_jwt.split('.').collect();
    let tampered_sig_b64 = URL_SAFE_NO_PAD.encode([0xAAu8; 64]);
    segs[2] = &tampered_sig_b64;
    let tampered_sig_jwt = segs.join(".");

    for (label, bad_tok) in [
        ("expired", expired_jwt),
        ("wrong_audience", wrong_aud_jwt),
        ("wrong_issuer", wrong_iss_jwt),
        ("alg_none_empty", alg_none_empty),
        ("alg_none_sig", alg_none_sig),
        ("wrong_signing_key", wrong_key_jwt),
        ("tampered_signature", tampered_sig_jwt),
    ] {
        let resp = client
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!("{base_url}/api/v1/audit"))
                    .header(header::AUTHORIZATION, format!("Bearer {bad_tok}"))
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "expected 401 Unauthorized for {label}"
        );
    }

    // 4. Valid EdDSA OIDC JWT -> 200 OK with verified audit entries for webhook, claim, and complete!
    let ok_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base_url}/api/v1/audit"))
                .header(header::AUTHORIZATION, format!("Bearer {valid_jwt}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);
    let audit_body: AuditListResponse = serde_json::from_slice(
        &ok_resp.into_body().collect().await.unwrap().to_bytes(),
    )
    .expect("deserialize AuditListResponse");

    let principal = audit_body.principal.expect("authenticated principal");
    assert_eq!(principal.subject, "sec-auditor-1");
    assert_eq!(
        principal.email.as_deref(),
        Some("auditor@makefast.internal")
    );
    assert_eq!(principal.roles, vec!["auditor"]);

    assert_eq!(audit_body.entries.len(), 3);
    // Newest first: job.complete, job.claim, webhook.github
    assert_eq!(audit_body.entries[0].action, "job.complete");
    assert_eq!(audit_body.entries[1].action, "job.claim");
    assert_eq!(audit_body.entries[2].action, "webhook.github");

    for entry in &audit_body.entries {
        assert_eq!(entry.surface, AuditSurface::ControlPlane);
        assert!(entry.allowed);
        assert!(
            verify_action_audit_entry(entry, &audit_pubkey)
                .expect("verify Ed25519 signature of audit entry"),
            "audit entry {} failed signature verification",
            entry.audit_id
        );
    }

    handle.shutdown().await;
}
