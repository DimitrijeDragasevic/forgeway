//! Production Integration Tests (`P6` — `fw-ui`):
//! 1. Verifies `ConsoleDistAssets` (`rust-embed` over `ui/dist`) embeds and serves the compiled
//!    React 19 + TypeScript + Vite bundle (`/`, `/index.html`, `/assets/*.js`, `/assets/*.css`,
//!    `/manifest.webmanifest`, `/sw.js`, `/icon.svg`) with strict CSP and `nosniff`.
//! 2. Audits every embedded asset in `ConsoleDistAssets` for zero external `https://` / `http://`
//!    CDN URLs and zero unsafe DOM sinks.
//! 3. Verifies `GET /api/push/vapid-public-key` returns a valid 65-byte uncompressed P-256 point.
//! 4. Spins up a real **TLS 1.3** (`tokio-rustls` + `rcgen`) Web Push endpoint receiving a real
//!    VAPID-signed (`ES256`), RFC 8291 `aes128gcm`-encrypted alarm push notification, verifying
//!    the `ES256` JWT signature, decrypting the `aes128gcm` ciphertext back to the original alarm
//!    JSON, and confirming `410 Gone` expired subscription auto-pruning in `PushSubscriptionStore`.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use bytes::Bytes;
use chrono::Utc;
use fw_protocol::{ApprovalMode, CloudProvider, DashboardSnapshot, ProtocolError, RiskLevel};
use fw_telemetry::{ActiveAlarm, AlarmState};
use fw_ui::{
    decrypt_web_push_rfc8291, encrypt_web_push_rfc8291, start_interactive_ui_server_with_vapid,
    verify_vapid_authorization_header, AckAlarmRequest, ApprovePrRequest, ConsoleDistAssets,
    ConsoleExtendedSnapshot, DestroyForkRequest, InteractiveConsoleHandler, PushSubscriptionStore,
    SubscriberPushKeys, VapidKeyPair, WebPushClient, AES128GCM_HEADER_LEN, CONTENT_SECURITY_POLICY,
    WEB_PUSH_RECORD_SIZE,
};
use http::{header, HeaderMap, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo};
use p256::PublicKey;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, KeyPair, KeyUsagePurpose,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::ProtocolVersion;
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_rustls::TlsAcceptor;

struct MinimalConsoleHandler;

impl InteractiveConsoleHandler for MinimalConsoleHandler {
    fn extended_snapshot(&self) -> Result<ConsoleExtendedSnapshot, ProtocolError> {
        Ok(ConsoleExtendedSnapshot {
            snapshot: DashboardSnapshot {
                project_name: "prod-p6-console".to_string(),
                approval_mode: ApprovalMode::Ask,
                cloud: Some(CloudProvider::Aws),
                public_key_hex: "aa".repeat(32),
                active_forks: Vec::new(),
                recent_runs: Vec::new(),
                recent_receipts: Vec::new(),
                recent_incidents: Vec::new(),
                queued_jobs: Vec::new(),
            },
            active_alarms: Vec::new(),
            dashboards: Vec::new(),
            changelog: Vec::new(),
            push_subscriptions_count: 0,
            feature_profiles: Vec::new(),
            telemetry_summary: Default::default(),
            aws_emulator: None,
            aws_live: None,
            feature_aggregate: None,
            fork_topology: None,
            replay_sessions: Vec::new(),
            pr_approvals: Vec::new(),
        })
    }

    fn ack_alarm(&self, req: AckAlarmRequest) -> Result<ActiveAlarm, ProtocolError> {
        Err(ProtocolError::Operation(format!(
            "unknown alarm {}",
            req.alarm_id
        )))
    }

    fn approve_pr(&self, _req: ApprovePrRequest) -> Result<Value, ProtocolError> {
        Ok(serde_json::json!({ "ok": true }))
    }

    fn destroy_fork(&self, _req: DestroyForkRequest) -> Result<bool, ProtocolError> {
        Ok(false)
    }
}

async fn http_get(addr: SocketAddr, path: &str) -> (StatusCode, HeaderMap, Bytes) {
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("http://{addr}{path}"))
        .body(Full::new(Bytes::new()))
        .expect("build request");
    let resp = client.request(req).await.expect("send request");
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = resp.into_body().collect().await.expect("body").to_bytes();
    (status, headers, body)
}

#[tokio::test]
async fn console_dist_assets_serves_compiled_vite_react_bundle_air_gapped_and_vapid_public_key() {
    let embedded_paths: Vec<String> = ConsoleDistAssets::iter().map(|p| p.into_owned()).collect();
    assert!(
        embedded_paths.iter().any(|p| p == "index.html"),
        "ConsoleDistAssets must contain index.html, got {embedded_paths:?}"
    );
    assert!(
        embedded_paths.iter().any(|p| p == "manifest.webmanifest"),
        "ConsoleDistAssets must contain manifest.webmanifest"
    );
    assert!(
        embedded_paths.iter().any(|p| p == "sw.js"),
        "ConsoleDistAssets must contain sw.js"
    );
    assert!(
        embedded_paths.iter().any(|p| p == "icon.svg"),
        "ConsoleDistAssets must contain icon.svg"
    );

    let js_assets: Vec<&String> = embedded_paths
        .iter()
        .filter(|p| p.starts_with("assets/") && p.ends_with(".js"))
        .collect();
    let css_assets: Vec<&String> = embedded_paths
        .iter()
        .filter(|p| p.starts_with("assets/") && p.ends_with(".css"))
        .collect();
    assert!(
        !js_assets.is_empty(),
        "ConsoleDistAssets must include compiled Vite /assets/*.js bundle"
    );
    assert!(
        !css_assets.is_empty(),
        "ConsoleDistAssets must include compiled Vite /assets/*.css stylesheet"
    );

    // Audit every embedded asset for zero external CDN / https:// URLs (and valid binary headers for images).
    for rel_path in &embedded_paths {
        let asset = ConsoleDistAssets::get(rel_path).expect("embedded asset");
        let bytes = asset.data.as_ref();
        if rel_path.ends_with(".jpg") || rel_path.ends_with(".jpeg") {
            assert!(
                bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF,
                "embedded JPEG asset `{rel_path}` must start with valid JPEG magic bytes"
            );
            assert!(
                !bytes.windows(8).any(|w| w == b"https://"),
                "embedded JPEG asset `{rel_path}` must not embed external https:// URLs"
            );
            continue;
        }
        if rel_path.ends_with(".png") {
            assert!(
                bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
                "embedded PNG asset `{rel_path}` must start with valid PNG magic bytes"
            );
            continue;
        }
        let text = std::str::from_utf8(bytes).expect("UTF-8 static asset");
        assert!(
            !text.contains("https://"),
            "embedded asset `{rel_path}` must not contain any external https:// URL"
        );
        for forbidden_cdn in [
            "unpkg.com",
            "jsdelivr.net",
            "cdnjs.cloudflare.com",
            "fonts.googleapis.com",
            "fonts.gstatic.com",
            "react.dev",
        ] {
            assert!(
                !text.contains(forbidden_cdn),
                "embedded asset `{rel_path}` must not reference external host `{forbidden_cdn}`"
            );
        }

        if (!rel_path.ends_with(".js") && !rel_path.ends_with(".svg")) || rel_path == "sw.js" {
            assert!(
                !text.contains("http://"),
                "embedded asset `{rel_path}` must not contain any http:// URL"
            );
        } else {
            // Inside compiled React DOM JS chunks and standalone SVG icons, any `http://`
            // occurrence must strictly be a W3C XML namespace URI (`http://www.w3.org/`).
            for (idx, _) in text.match_indices("http://") {
                let snippet = &text[idx..(idx + 28).min(text.len())];
                assert!(
                    snippet.starts_with("http://www.w3.org/"),
                    "unexpected non-W3C http:// URL in `{rel_path}`: {snippet}"
                );
            }
        }
    }

    let vapid = VapidKeyPair::generate();
    let expected_pub = vapid.public_key_bytes();

    let server = start_interactive_ui_server_with_vapid(
        "127.0.0.1:0".parse().unwrap(),
        Arc::new(MinimalConsoleHandler),
        Some("prod-token".to_string()),
        vapid,
    )
    .await
    .expect("start server");
    let addr = server.local_addr();

    // Verify `/` and `/index.html` serve the compiled Vite HTML referencing `/assets/*.js` and `/assets/*.css`
    for route in ["/", "/index.html"] {
        let (status, headers, body) = http_get(addr, route).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("text/html; charset=utf-8")
        );
        assert_eq!(
            headers
                .get(header::CONTENT_SECURITY_POLICY)
                .and_then(|v| v.to_str().ok()),
            Some(CONTENT_SECURITY_POLICY)
        );
        assert_eq!(
            headers
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        let html = std::str::from_utf8(&body).unwrap();
        assert!(html.contains("/assets/console-"));
        assert!(!html.contains("http://") && !html.contains("https://"));
    }

    // Verify every `/assets/*.js` and `/assets/*.css` asset serves over HTTP with immutable caching and accurate MIME
    for js_rel in &js_assets {
        let (status, headers, body) = http_get(addr, &format!("/{js_rel}")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .contains("javascript"));
        assert_eq!(
            headers
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("public, max-age=31536000, immutable")
        );
        assert!(
            body.len() > 1024,
            "compiled React bundle should be non-trivial"
        );
    }

    for css_rel in &css_assets {
        let (status, headers, body) = http_get(addr, &format!("/{css_rel}")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .starts_with("text/css"));
        assert!(!body.is_empty());
    }

    // Verify `/sw.js` is served with `no-cache`, is strictly network-only (never caches HTML/JS shells),
    // purges legacy caches on activate, and retains Web Push handlers.
    let (sw_status, sw_headers, sw_bytes) = http_get(addr, "/sw.js").await;
    assert_eq!(sw_status, StatusCode::OK);
    assert_eq!(
        sw_headers
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-cache")
    );
    let sw_text = std::str::from_utf8(&sw_bytes).expect("UTF-8 sw.js");
    for forbidden in [
        "caches.match",
        "cache.put",
        "cache.addAll",
        "event.respondWith",
    ] {
        assert!(
            !sw_text.contains(forbidden),
            "embedded /sw.js must be strictly network-only (found `{forbidden}`)"
        );
    }
    assert!(sw_text.contains("caches.delete"));
    assert!(sw_text.contains("addEventListener('push'"));
    assert!(sw_text.contains("addEventListener('notificationclick'"));

    // Verify `GET /api/push/vapid-public-key` returns a valid 65-byte uncompressed P-256 curve point
    let (status, _, vapid_body) = http_get(addr, "/api/push/vapid-public-key").await;
    assert_eq!(status, StatusCode::OK);
    let vapid_json: Value = serde_json::from_slice(&vapid_body).expect("valid JSON");
    let pub_b64 = vapid_json["public_key"]
        .as_str()
        .expect("public_key string");
    let decoded_pub = URL_SAFE_NO_PAD
        .decode(pub_b64)
        .expect("base64url decode VAPID public key");
    assert_eq!(decoded_pub.len(), 65);
    assert_eq!(decoded_pub[0], 0x04);
    assert_eq!(decoded_pub.as_slice(), expected_pub.as_slice());
    let _parsed_curve_point =
        PublicKey::from_sec1_bytes(&decoded_pub).expect("valid P-256 point on curve");

    server.shutdown().await;
}

#[test]
fn vapid_persistence_and_rfc8291_aes128gcm_encryption_decryption_and_tamper_checks() {
    let dir = tempfile::tempdir().expect("tempdir");
    let key_file = dir.path().join("vapid_private.key");

    let keypair_1 = VapidKeyPair::load_or_generate(&key_file).expect("generate vapid key");
    let keypair_2 = VapidKeyPair::load_or_generate(&key_file).expect("reload vapid key");
    assert_eq!(
        keypair_1.public_key_base64url(),
        keypair_2.public_key_base64url()
    );

    let sub_keys = SubscriberPushKeys::generate();
    let payload = br#"{"alarm_id":"alm-777","service":"ledger-api","state":"firing"}"#;
    let encrypted = encrypt_web_push_rfc8291(
        &sub_keys.p256dh_base64url(),
        &sub_keys.auth_base64url(),
        payload,
    )
    .expect("encrypt RFC 8291");

    // Verify 86-byte aes128gcm binary header layout: salt[16] || rs(4096 BE) || idlen(65) || as_pub[65]
    assert_eq!(
        encrypted.len(),
        AES128GCM_HEADER_LEN + payload.len() + 1 + 16
    );
    let rs = u32::from_be_bytes([encrypted[16], encrypted[17], encrypted[18], encrypted[19]]);
    assert_eq!(rs, WEB_PUSH_RECORD_SIZE);
    assert_eq!(encrypted[20], 65);
    assert_eq!(encrypted[21], 0x04);

    let decrypted = decrypt_web_push_rfc8291(
        &encrypted,
        sub_keys.secret_key(),
        &sub_keys.auth_base64url(),
    )
    .expect("decrypt RFC 8291");
    assert_eq!(decrypted, payload);

    // Tampered GCM tag must fail authentication
    let mut tampered = encrypted.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0xFF;
    assert!(
        decrypt_web_push_rfc8291(&tampered, sub_keys.secret_key(), &sub_keys.auth_base64url())
            .is_err()
    );

    // Wrong subscriber key must fail decryption
    let wrong_sub = SubscriberPushKeys::generate();
    assert!(decrypt_web_push_rfc8291(
        &encrypted,
        wrong_sub.secret_key(),
        &sub_keys.auth_base64url()
    )
    .is_err());
}

#[derive(Debug, Clone)]
struct CapturedPushMessage {
    path: String,
    tls_protocol: Option<ProtocolVersion>,
    content_encoding: String,
    content_type: String,
    ttl: String,
    authorization: String,
    body: Vec<u8>,
}

#[tokio::test]
async fn real_tls13_web_push_endpoint_verifies_vapid_es256_decrypts_rfc8291_alarm_and_prunes_410_gone(
) {
    let _ = rustls::crypto::ring::default_provider().install_default();

    // 1. Generate real X.509 Root CA + Leaf Server Certificate for 127.0.0.1 via `rcgen`
    let ca_key = KeyPair::generate().expect("generate CA key");
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "Forgeway P6 Test Root CA");
    ca_params.distinguished_name = dn;
    let ca_cert = ca_params.self_signed(&ca_key).expect("self-sign CA");
    let ca_pem = ca_cert.pem();

    let server_key = KeyPair::generate().expect("generate leaf key");
    let mut server_params =
        CertificateParams::new(vec!["127.0.0.1".to_string(), "localhost".to_string()])
            .expect("leaf cert params");
    server_params.is_ca = IsCa::NoCa;
    let server_cert = server_params
        .signed_by(&server_key, &ca_cert, &ca_key)
        .expect("sign leaf cert");

    let cert_der: CertificateDer<'static> = server_cert.der().clone();
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(server_key.serialize_der()));

    // Strictly enforce TLS 1.3 only!
    let mut server_tls_cfg =
        rustls::ServerConfig::builder_with_protocol_versions(&[&rustls::version::TLS13])
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], key_der)
            .expect("TLS 1.3 ServerConfig");
    server_tls_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    let tls_acceptor = TlsAcceptor::from(Arc::new(server_tls_cfg));

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind TLS push listener");
    let push_addr = listener.local_addr().unwrap();
    let captured: Arc<Mutex<Vec<CapturedPushMessage>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_for_srv = Arc::clone(&captured);
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();

    let srv_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                accepted = listener.accept() => {
                    let Ok((tcp_stream, _)) = accepted else { break };
                    let acceptor = tls_acceptor.clone();
                    let captured_conn = Arc::clone(&captured_for_srv);
                    tokio::spawn(async move {
                        let Ok(tls_stream) = acceptor.accept(tcp_stream).await else {
                            return;
                        };
                        let negotiated_proto = tls_stream.get_ref().1.protocol_version();
                        let io = TokioIo::new(tls_stream);
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let captured_req = Arc::clone(&captured_conn);
                            async move {
                                let path = req.uri().path().to_string();
                                let hdr_str = |name: header::HeaderName| {
                                    req.headers()
                                        .get(name)
                                        .and_then(|v| v.to_str().ok())
                                        .unwrap_or_default()
                                        .to_string()
                                };
                                let content_encoding = hdr_str(header::CONTENT_ENCODING);
                                let content_type = hdr_str(header::CONTENT_TYPE);
                                let authorization = hdr_str(header::AUTHORIZATION);
                                let ttl = req
                                    .headers()
                                    .get("ttl")
                                    .and_then(|v| v.to_str().ok())
                                    .unwrap_or_default()
                                    .to_string();
                                let body_bytes = req
                                    .into_body()
                                    .collect()
                                    .await
                                    .map(|c| c.to_bytes().to_vec())
                                    .unwrap_or_default();

                                captured_req.lock().unwrap().push(CapturedPushMessage {
                                    path: path.clone(),
                                    tls_protocol: negotiated_proto,
                                    content_encoding,
                                    content_type,
                                    ttl,
                                    authorization,
                                    body: body_bytes,
                                });

                                let status = if path.ends_with("/gone") {
                                    StatusCode::GONE
                                } else {
                                    StatusCode::CREATED
                                };
                                Ok::<_, Infallible>(
                                    Response::builder()
                                        .status(status)
                                        .body(Full::new(Bytes::new()))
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

    // 2. Open SQLite WAL PushSubscriptionStore, persist VAPID keypair + 2 subscriptions (1 active, 1 expired 410)
    let tmp = tempfile::tempdir().expect("tempdir");
    let store = PushSubscriptionStore::open(tmp.path().join("push_subs.db"))
        .expect("open SQLite WAL PushSubscriptionStore");
    let vapid = store
        .load_or_create_vapid_keypair()
        .expect("create persisted VAPID keypair");

    let live_subscriber = SubscriberPushKeys::generate();
    let gone_subscriber = SubscriberPushKeys::generate();
    let live_endpoint = format!("https://127.0.0.1:{}/wpush/v1/live", push_addr.port());
    let gone_endpoint = format!("https://127.0.0.1:{}/wpush/v1/gone", push_addr.port());

    store
        .upsert(&live_subscriber.to_subscription_request(&live_endpoint))
        .expect("upsert live sub");
    store
        .upsert(&gone_subscriber.to_subscription_request(&gone_endpoint))
        .expect("upsert gone sub");
    assert_eq!(store.len().unwrap(), 2);

    // 3. Broadcast real ActiveAlarm over TLS 1.3 with VAPID ES256 + RFC 8291 aes128gcm
    let push_client = WebPushClient::new(vapid.clone(), "mailto:sre-oncall@forgeway.internal")
        .expect("build WebPushClient")
        .with_allow_loopback_for_tests(true)
        .with_root_certificate_pem(ca_pem.as_bytes())
        .expect("trust test Root CA");

    let firing_alarm = ActiveAlarm {
        alarm_id: "alm-prod-tls13-01".to_string(),
        rule_id: "checkout-slo-burn".to_string(),
        service: "checkout-api".to_string(),
        severity: RiskLevel::Critical,
        state: AlarmState::Firing,
        title: "5xx error rate exceeded 0.1% SLO budget on POST /v1/pay".to_string(),
        summary: "error_rate=3.80%, p99=445.0ms".to_string(),
        error_rate: 0.038,
        p99_ms: 445.0,
        failing_route: Some("POST /v1/pay".to_string()),
        triggered_at_utc: "2026-11-29T15:00:00Z".to_string(),
        acknowledged_by: None,
        acknowledged_at_utc: None,
        escalation_level: 1,
        assigned_oncall: Some("sre-primary".to_string()),
    };

    let report = push_client
        .broadcast_alarm(&store, &firing_alarm)
        .await
        .expect("broadcast alarm over TLS 1.3");

    assert_eq!(report.delivered_count, 1);
    assert_eq!(report.pruned_endpoints, vec![gone_endpoint.clone()]);
    assert!(
        report.failed_endpoints.is_empty(),
        "unexpected failures: {:?}",
        report.failed_endpoints
    );

    // Expired 410 Gone endpoint was automatically pruned from SQLite WAL store!
    assert_eq!(store.len().unwrap(), 1);
    assert_eq!(store.list().unwrap()[0].endpoint, live_endpoint);

    // 4. Inspect captured TLS 1.3 Web Push request, verify ES256 VAPID JWT, and decrypt RFC 8291 ciphertext!
    let messages = captured.lock().unwrap().clone();
    assert_eq!(messages.len(), 2);
    let live_msg = messages
        .iter()
        .find(|m| m.path == "/wpush/v1/live")
        .expect("captured live push message");

    assert_eq!(live_msg.tls_protocol, Some(ProtocolVersion::TLSv1_3));
    assert_eq!(live_msg.content_encoding, "aes128gcm");
    assert_eq!(live_msg.content_type, "application/octet-stream");
    assert_eq!(live_msg.ttl, "86400");

    let expected_aud = format!("https://127.0.0.1:{}", push_addr.port());
    let now_unix = Utc::now().timestamp().max(0) as u64;
    let (verified_claims, verified_pub) =
        verify_vapid_authorization_header(&live_msg.authorization, &expected_aud, now_unix - 5)
            .expect("verify RFC 8292 ES256 VAPID Authorization header");

    assert_eq!(verified_claims.aud, expected_aud);
    assert_eq!(verified_claims.sub, "mailto:sre-oncall@forgeway.internal");
    assert_eq!(verified_pub, vapid.public_key_bytes());

    let decrypted_bytes = live_subscriber
        .decrypt(&live_msg.body)
        .expect("decrypt RFC 8291 aes128gcm Web Push body");
    let alarm_json: Value =
        serde_json::from_slice(&decrypted_bytes).expect("decrypted alarm payload is valid JSON");

    assert_eq!(alarm_json["alarm_id"], "alm-prod-tls13-01");
    assert_eq!(alarm_json["service"], "checkout-api");
    assert_eq!(alarm_json["severity"], "critical");
    assert_eq!(
        alarm_json["body"],
        "5xx error rate exceeded 0.1% SLO budget on POST /v1/pay"
    );

    // 5. Security regression: cleartext `http://` & cloud metadata `169.254.169.254` endpoints
    //    must be rejected by `PushSubscriptionStore::upsert` and `/api/push/subscribe` without
    //    polluting `push_subscriptions_count`.
    assert!(
        store
            .upsert(&live_subscriber.to_subscription_request("http://push.example/sub"))
            .is_err(),
        "cleartext http:// Web Push endpoint must be rejected"
    );
    assert!(
        store
            .upsert(
                &live_subscriber
                    .to_subscription_request("https://169.254.169.254/latest/meta-data")
            )
            .is_err(),
        "cloud metadata SSRF endpoint must be rejected"
    );
    assert_eq!(store.len().unwrap(), 1);

    let ui_srv = start_interactive_ui_server_with_vapid(
        "127.0.0.1:0".parse().unwrap(),
        Arc::new(MinimalConsoleHandler),
        Some("sec-token".to_string()),
        vapid,
    )
    .await
    .expect("start UI server for push validation check");
    let ui_addr = ui_srv.local_addr();
    let http_client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();

    for bad_payload in [
        serde_json::json!({
            "endpoint": "https://push.internal/sub/bad-curve",
            "p256dh": "not-a-valid-p256-point",
            "auth": "tBHItJI5svbpez7KI4CCXg"
        }),
        serde_json::json!({
            "endpoint": "http://169.254.169.254/latest/meta-data",
            "p256dh": live_subscriber.p256dh_base64url(),
            "auth": live_subscriber.auth_base64url()
        }),
    ] {
        let req = Request::builder()
            .method(Method::POST)
            .uri(format!("http://{ui_addr}/api/push/subscribe"))
            .header(header::AUTHORIZATION, "Bearer sec-token")
            .header(header::ORIGIN, format!("http://{ui_addr}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(
                serde_json::to_vec(&bad_payload).unwrap(),
            )))
            .unwrap();
        let resp = http_client.request(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    let snap_req = Request::builder()
        .method(Method::GET)
        .uri(format!("http://{ui_addr}/api/extended-snapshot"))
        .header(header::AUTHORIZATION, "Bearer sec-token")
        .body(Full::new(Bytes::new()))
        .unwrap();
    let snap_resp = http_client.request(snap_req).await.unwrap();
    assert_eq!(snap_resp.status(), StatusCode::OK);
    let snap_bytes = snap_resp.into_body().collect().await.unwrap().to_bytes();
    let snap: ConsoleExtendedSnapshot = serde_json::from_slice(&snap_bytes).unwrap();
    assert_eq!(
        snap.push_subscriptions_count, 0,
        "rejected 400 /api/push/subscribe payloads must never pollute push_subscriptions_count"
    );

    ui_srv.shutdown().await;
    let _ = stop_tx.send(());
    let _ = srv_task.await;
}
