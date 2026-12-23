use std::collections::BTreeMap;
use std::convert::Infallible;
use std::future::Future;
use std::io::Write as _;
use std::net::{SocketAddr, TcpListener as StdTcpListener};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use flate2::write::GzEncoder;
use flate2::Compression;
use http::header::{HeaderName, HeaderValue, CONTENT_ENCODING, CONTENT_TYPE, HOST};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_protocol::{
    sha256_hex, BehavioralDiffKind, HttpMessage, OutboundCall, RecordedExchange, ReplayCorpus,
    ReplayPolicyConfig, INTERNAL_BODY_BASE64_HEADER,
};
use mf_replay::{
    detect_postgres_plan_regressions, evaluate_trifork_responses, load_corpus,
    parse_postgres_explain_json, prove_postgres_migrations_under_replay, replay_corpus_repeatedly,
    run_trifork_proof_live, run_trifork_proof_live_with_tls, save_corpus, start_egress_stub_server,
    start_recording_proxy, start_recording_proxy_with_tls, PostgresMigrationConfig, ReplayError,
};
use rcgen::{BasicConstraints, CertificateParams, DistinguishedName, IsCa, KeyPair};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_postgres::NoTls;
use tokio_rustls::{TlsAcceptor, TlsConnector};

// ---------------------------------------------------------------------------
// Shared HTTP / HTTPS Test Server Helpers
// ---------------------------------------------------------------------------

struct EphemeralServer {
    addr: SocketAddr,
    shutdown_tx: Option<watch::Sender<bool>>,
    task: Option<JoinHandle<()>>,
}

impl EphemeralServer {
    fn http_origin(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn https_origin(&self) -> String {
        format!("https://{}", self.addr)
    }
}

impl Drop for EphemeralServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

async fn spawn_http_server<F, Fut>(handler: F) -> EphemeralServer
where
    F: Fn(Request<Incoming>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Response<Full<Bytes>>> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let handler = Arc::new(handler);
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { continue };
                    let _ = stream.set_nodelay(true);
                    let h = Arc::clone(&handler);
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req| {
                            let h = Arc::clone(&h);
                            async move { Ok::<_, Infallible>(h(req).await) }
                        });
                        let _ = hyper::server::conn::http1::Builder::new()
                            .serve_connection(io, svc)
                            .await;
                    });
                }
            }
        }
    });

    EphemeralServer {
        addr,
        shutdown_tx: Some(shutdown_tx),
        task: Some(task),
    }
}

struct LocalTestCa {
    ca_cert_pem: String,
    server_config: Arc<rustls::ServerConfig>,
}

fn build_local_https_ca(sans: Vec<String>) -> LocalTestCa {
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let mut dn = DistinguishedName::new();
    dn.push(rcgen::DnType::CommonName, "Makefast Test Root CA");
    ca_params.distinguished_name = dn;
    let ca_key = KeyPair::generate().expect("generate test CA key");
    let ca_cert = ca_params.self_signed(&ca_key).expect("self-sign test CA");
    let ca_cert_pem = ca_cert.pem();

    let leaf_params = CertificateParams::new(sans).expect("leaf cert params");
    let leaf_key = KeyPair::generate().expect("generate leaf key");
    let leaf_cert = leaf_params
        .signed_by(&leaf_key, &ca_cert, &ca_key)
        .expect("sign leaf cert");

    let cert_chain = vec![
        CertificateDer::from(leaf_cert.der().to_vec()),
        CertificateDer::from(ca_cert.der().to_vec()),
    ];
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut cfg = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(cert_chain, key_der)
        .expect("rustls ServerConfig");
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];

    LocalTestCa {
        ca_cert_pem,
        server_config: Arc::new(cfg),
    }
}

async fn spawn_https_server<F, Fut>(
    server_config: Arc<rustls::ServerConfig>,
    handler: F,
) -> EphemeralServer
where
    F: Fn(Request<Incoming>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Response<Full<Bytes>>> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let handler = Arc::new(handler);
    let acceptor = TlsAcceptor::from(server_config);
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { continue };
                    let _ = stream.set_nodelay(true);
                    let h = Arc::clone(&handler);
                    let acc = acceptor.clone();
                    tokio::spawn(async move {
                        let Ok(tls_stream) = acc.accept(stream).await else { return };
                        let io = TokioIo::new(tls_stream);
                        let svc = service_fn(move |req| {
                            let h = Arc::clone(&h);
                            async move { Ok::<_, Infallible>(h(req).await) }
                        });
                        let _ = hyper::server::conn::http1::Builder::new()
                            .serve_connection(io, svc)
                            .await;
                    });
                }
            }
        }
    });

    EphemeralServer {
        addr,
        shutdown_tx: Some(shutdown_tx),
        task: Some(task),
    }
}

async fn send_raw_http1_bytes(
    addr: SocketAddr,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    body: Bytes,
) -> (u16, BTreeMap<String, String>, Bytes) {
    let stream = TcpStream::connect(addr).await.expect("connect");
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let mut builder = Request::builder().method(method).uri(path);
    {
        let hdrs = builder.headers_mut().expect("headers_mut");
        let has_host = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host"));
        if !has_host {
            hdrs.insert(HOST, HeaderValue::from_str(&addr.to_string()).unwrap());
        }
        for (k, v) in headers {
            hdrs.append(
                HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
    }

    let req = builder.body(Full::new(body)).unwrap();
    let resp = sender.send_request(req).await.expect("send_request");
    let status = resp.status().as_u16();
    let mut resp_headers = BTreeMap::new();
    for (k, v) in resp.headers() {
        resp_headers.insert(
            k.as_str().to_ascii_lowercase(),
            v.to_str().unwrap_or_default().to_string(),
        );
    }
    let resp_body = resp.into_body().collect().await.unwrap().to_bytes();
    (status, resp_headers, resp_body)
}

fn gzip_bytes(payload: &[u8]) -> Vec<u8> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(payload).expect("write gzip");
    enc.finish().expect("finish gzip")
}

fn sample_protobuf_bytes() -> Vec<u8> {
    vec![
        0x08, 0x96, 0x01, 0x12, 0x09, 0x00, 0xff, 0xfe, 0x80, 0x81, 0x9f, 0xc3, 0x28, 0x00, 0x1a,
        0x04, 0xde, 0xad, 0xbe, 0xef,
    ]
}

fn sample_png_bytes() -> Vec<u8> {
    vec![
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xde,
    ]
}

// ---------------------------------------------------------------------------
// 1. Binary-Safe Recording, Persistence, Stubbing & Tri-Fork Diff Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn binary_payloads_round_trip_without_utf8_corruption_and_detect_single_byte_diff() {
    let gz_resp = Arc::new(gzip_bytes(
        br#"{"invoice_id":"inv_42","amount_cents":19900}"#,
    ));
    let proto_req = Arc::new(sample_protobuf_bytes());
    let proto_resp = Arc::new(vec![
        0x0a, 0x06, 0x00, 0xff, 0xfe, 0x80, 0xf0, 0x90, 0x10, 0x2a,
    ]);
    let png_resp = Arc::new(sample_png_bytes());

    let seen_proto_req: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));

    let make_server = |flip_proto_byte: bool, record_seen: Option<Arc<Mutex<Vec<Vec<u8>>>>>| {
        let gz = Arc::clone(&gz_resp);
        let pr = Arc::clone(&proto_resp);
        let png = Arc::clone(&png_resp);
        spawn_http_server(move |req: Request<Incoming>| {
            let gz = Arc::clone(&gz);
            let pr = Arc::clone(&pr);
            let png = Arc::clone(&png);
            let seen = record_seen.clone();
            async move {
                let path = req.uri().path().to_string();
                let req_body = req.into_body().collect().await.unwrap().to_bytes();
                if path == "/api/protobuf" {
                    if let Some(buf) = seen {
                        buf.lock().unwrap().push(req_body.to_vec());
                    }
                    let mut out = (*pr).clone();
                    if flip_proto_byte {
                        // Flip 0xfe -> 0xfd: BOTH are invalid UTF-8 bytes that previously
                        // collapsed identically into U+FFFD under String::from_utf8_lossy!
                        out[4] = 0xfd;
                    }
                    return Response::builder()
                        .status(StatusCode::OK)
                        .header(CONTENT_TYPE, "application/x-protobuf")
                        .body(Full::new(Bytes::from(out)))
                        .unwrap();
                }
                if path == "/api/gzip" {
                    return Response::builder()
                        .status(StatusCode::OK)
                        .header(CONTENT_TYPE, "application/json")
                        .header(CONTENT_ENCODING, "gzip")
                        .body(Full::new(Bytes::from((*gz).clone())))
                        .unwrap();
                }
                if path == "/assets/pixel.png" {
                    return Response::builder()
                        .status(StatusCode::OK)
                        .header(CONTENT_TYPE, "image/png")
                        .body(Full::new(Bytes::from((*png).clone())))
                        .unwrap();
                }
                Response::builder()
                    .status(StatusCode::OK)
                    .header(CONTENT_TYPE, "application/json")
                    .body(Full::new(Bytes::from_static(br#"{"utf8":true}"#)))
                    .unwrap()
            }
        })
    };

    let base_a = make_server(false, Some(Arc::clone(&seen_proto_req))).await;
    let base_b = make_server(false, None).await;
    let cand_ok = make_server(false, None).await;
    let cand_flipped = make_server(true, None).await;

    // 1. Record binary & UTF-8 exchanges through RecordingProxy with scrub_pii = true.
    let recorder =
        start_recording_proxy("127.0.0.1:0".parse().unwrap(), base_a.http_origin(), true)
            .await
            .expect("start recording proxy");

    let (st1, _, b1) = send_raw_http1_bytes(
        recorder.local_addr(),
        Method::GET,
        "/api/gzip",
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(st1, 200);
    assert_eq!(b1.as_ref(), gz_resp.as_slice());

    let (st2, _, b2) = send_raw_http1_bytes(
        recorder.local_addr(),
        Method::POST,
        "/api/protobuf",
        &[
            ("content-type", "application/x-protobuf"),
            // Attempt to spoof internal header on the wire; must be stripped.
            (INTERNAL_BODY_BASE64_HEADER, "c3Bvb2ZlZA=="),
        ],
        Bytes::from((*proto_req).clone()),
    )
    .await;
    assert_eq!(st2, 200);
    assert_eq!(b2.as_ref(), proto_resp.as_slice());

    let (st3, _, b3) = send_raw_http1_bytes(
        recorder.local_addr(),
        Method::GET,
        "/assets/pixel.png",
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(st3, 200);
    assert_eq!(b3.as_ref(), png_resp.as_slice());

    let (st4, _, b4) = send_raw_http1_bytes(
        recorder.local_addr(),
        Method::GET,
        "/api/json",
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(st4, 200);
    assert_eq!(b4.as_ref(), br#"{"utf8":true}"#);

    let corpus = recorder.snapshot_corpus("binary-roundtrip");
    recorder.shutdown();

    assert_eq!(corpus.exchanges.len(), 4);
    assert!(corpus.exchanges[0].recorded_response.is_binary_body());
    assert_eq!(
        corpus.exchanges[0].recorded_response.raw_body_bytes(),
        *gz_resp
    );
    assert!(corpus.exchanges[1].inbound_request.is_binary_body());
    assert_eq!(
        corpus.exchanges[1].inbound_request.raw_body_bytes(),
        *proto_req
    );
    assert_eq!(
        corpus.exchanges[1].recorded_response.raw_body_bytes(),
        *proto_resp
    );
    assert_eq!(
        corpus.exchanges[2].recorded_response.raw_body_bytes(),
        *png_resp
    );
    // Plain UTF-8 JSON must NOT carry base64 bloat.
    assert!(!corpus.exchanges[3].recorded_response.is_binary_body());
    assert_eq!(corpus.exchanges[3].recorded_response.body_base64(), None);

    // 2. Persist corpus to JSON on disk and verify clean top-level `body_base64` serialization
    //    (never leaking `x-makefast-body-base64` inside serialized `headers`) + bit-exact reload.
    let tmp = TempDir::new().expect("tempdir");
    let corpus_path = tmp.path().join("binary-corpus.json");
    save_corpus(&corpus_path, &corpus).expect("save corpus");
    let raw_json = std::fs::read_to_string(&corpus_path).expect("read corpus json");
    assert!(raw_json.contains("\"body_base64\""));
    assert!(!raw_json.contains(INTERNAL_BODY_BASE64_HEADER));

    let reloaded = load_corpus(&corpus_path).expect("load corpus");
    assert_eq!(
        reloaded.exchanges[0].recorded_response.raw_body_bytes(),
        *gz_resp
    );
    assert_eq!(
        reloaded.exchanges[1].inbound_request.raw_body_bytes(),
        *proto_req
    );
    assert_eq!(
        reloaded.exchanges[2].recorded_response.raw_body_bytes(),
        *png_resp
    );
    assert!(!reloaded.exchanges[3].recorded_response.is_binary_body());

    // 3. Tri-Fork live replay: identical binary candidate passes 100% and replays exact request bytes.
    seen_proto_req.lock().unwrap().clear();
    let pass_report = run_trifork_proof_live(
        &reloaded,
        &base_a.http_origin(),
        &base_b.http_origin(),
        &cand_ok.http_origin(),
        &ReplayPolicyConfig::default(),
        None,
    )
    .await
    .expect("trifork pass");
    assert!(
        pass_report.passed,
        "expected identical binary Tri-Fork pass: {pass_report:?}"
    );
    assert_eq!(pass_report.identical_count, 4);
    assert_eq!(pass_report.breaking_deltas, 0);
    assert_eq!(seen_proto_req.lock().unwrap()[0], *proto_req);

    // 4. Tri-Fork live replay: single invalid-UTF-8 byte flip (0xfe -> 0xfd) is detected!
    let fail_report = run_trifork_proof_live(
        &reloaded,
        &base_a.http_origin(),
        &base_b.http_origin(),
        &cand_flipped.http_origin(),
        &ReplayPolicyConfig::default(),
        None,
    )
    .await
    .expect("trifork fail");
    assert!(
        !fail_report.passed,
        "single-byte binary flip MUST fail Tri-Fork proof"
    );
    assert_eq!(fail_report.breaking_deltas, 1);
    assert_eq!(
        fail_report.deltas[0].kind,
        BehavioralDiffKind::BodyTextChanged
    );
    assert!(
        fail_report.deltas[0]
            .candidate_summary
            .contains("first_diff_offset=4"),
        "expected diff offset 4, got: {}",
        fail_report.deltas[0].candidate_summary
    );

    // 5. Repeat replay over binary endpoints stays 100% bit-exact.
    let rep = replay_corpus_repeatedly(&reloaded, &cand_ok.http_origin(), 3, None)
        .await
        .expect("repeat replay");
    assert!(
        rep.all_identical,
        "repeat binary replay mismatches: {:?}",
        rep.mismatches
    );

    // 6. Egress stub server serves binary responses bit-for-bit without leaking internal headers.
    let mut binary_stub = OutboundCall {
        target_origin: "https://cdn.example.com".to_string(),
        method: "GET".to_string(),
        path_and_query: "/assets/pixel.png".to_string(),
        request_body_sha256: sha256_hex(b""),
        status: 200,
        response_headers: BTreeMap::from([("content-type".to_string(), "image/png".to_string())]),
        response_body_utf8: String::new(),
    };
    binary_stub.set_response_body_bytes(&png_resp);

    let stub_server = start_egress_stub_server("127.0.0.1:0".parse().unwrap(), vec![binary_stub])
        .await
        .expect("start stub server");
    let (stub_status, stub_hdrs, stub_body) = send_raw_http1_bytes(
        stub_server.local_addr(),
        Method::GET,
        "/assets/pixel.png",
        &[("x-makefast-target-origin", "https://cdn.example.com")],
        Bytes::new(),
    )
    .await;
    assert_eq!(stub_status, 200);
    assert_eq!(stub_body.as_ref(), png_resp.as_slice());
    assert!(!stub_hdrs.contains_key(INTERNAL_BODY_BASE64_HEADER));
    stub_server.shutdown();

    // Pure unit sanity check on evaluate_trifork_responses with 0xfe vs 0xfd directly:
    let mut msg_a = HttpMessage {
        status: Some(200),
        ..Default::default()
    };
    msg_a.set_body_bytes(&[0x00, 0xff, 0xfe, 0x80]);
    let msg_b = msg_a.clone();
    let mut msg_c = HttpMessage {
        status: Some(200),
        ..Default::default()
    };
    msg_c.set_body_bytes(&[0x00, 0xff, 0xfd, 0x80]);
    let single_corpus = ReplayCorpus {
        corpus_id: "unit-bin".to_string(),
        created_at_utc: "2026-12-08T00:00:00Z".to_string(),
        pii_scrubbed: false,
        exchanges: vec![RecordedExchange {
            exchange_id: "ex-bin-1".to_string(),
            recorded_at_utc: "2026-12-08T00:00:00Z".to_string(),
            inbound_request: HttpMessage {
                method: Some("GET".to_string()),
                path: Some("/bin".to_string()),
                ..Default::default()
            },
            recorded_response: msg_a.clone(),
            outbound_calls: Vec::new(),
            sql_query_count: None,
        }],
    };
    let pure_diff = evaluate_trifork_responses(
        &single_corpus,
        &[msg_a],
        &[msg_b],
        &[msg_c],
        &[None],
        &[None],
        &ReplayPolicyConfig::default(),
        None,
    );
    assert!(!pure_diff.passed);
    assert_eq!(pure_diff.breaking_deltas, 1);
    assert!(pure_diff.deltas[0]
        .candidate_summary
        .contains("first_diff_offset=2"));
}

// ---------------------------------------------------------------------------
// 2. Live HTTPS / TLS 1.3 Upstream & Stub Server CONNECT Tunnel Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn live_https_tls_verification_recording_and_trifork_replay() {
    let ca = build_local_https_ca(vec!["127.0.0.1".to_string(), "localhost".to_string()]);
    let ca_pem_bytes = ca.ca_cert_pem.as_bytes().to_vec();

    let make_tls_app = |price: i64| {
        spawn_https_server(
            Arc::clone(&ca.server_config),
            move |req: Request<Incoming>| async move {
                let path = req.uri().path().to_string();
                let body = serde_json::json!({
                    "path": path,
                    "price_cents": price,
                    "tls": true,
                })
                .to_string();
                Response::builder()
                    .status(StatusCode::OK)
                    .header(CONTENT_TYPE, "application/json")
                    .body(Full::new(Bytes::from(body)))
                    .unwrap()
            },
        )
    };

    let base_a = make_tls_app(4200).await;
    let base_b = make_tls_app(4200).await;
    let cand_ok = make_tls_app(4200).await;
    let cand_bad = make_tls_app(9999).await;

    // 1. Strict TLS verification: connecting WITHOUT the custom CA PEM must reject untrusted self-signed cert!
    let untrusted_recorder =
        start_recording_proxy("127.0.0.1:0".parse().unwrap(), base_a.https_origin(), false)
            .await
            .expect("start recorder without custom CA");
    let (bad_gw_status, _, bad_gw_body) = send_raw_http1_bytes(
        untrusted_recorder.local_addr(),
        Method::GET,
        "/v1/quote",
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(
        bad_gw_status,
        502,
        "untrusted TLS cert must fail closed with 502 Bad Gateway, got: {}",
        String::from_utf8_lossy(&bad_gw_body)
    );
    assert!(
        String::from_utf8_lossy(&bad_gw_body).contains("TLS"),
        "expected TLS verification error detail, got: {}",
        String::from_utf8_lossy(&bad_gw_body)
    );
    untrusted_recorder.shutdown();

    // Invalid custom CA PEM must be rejected eagerly.
    let bad_ca_err = start_recording_proxy_with_tls(
        "127.0.0.1:0".parse().unwrap(),
        base_a.https_origin(),
        false,
        Some(b"not-a-valid-pem".to_vec()),
    )
    .await;
    assert!(matches!(bad_ca_err, Err(ReplayError::Tls(_))));

    // 2. Record live HTTPS traffic with custom CA PEM trusted.
    let recorder = start_recording_proxy_with_tls(
        "127.0.0.1:0".parse().unwrap(),
        base_a.https_origin(),
        false,
        Some(ca_pem_bytes.clone()),
    )
    .await
    .expect("start HTTPS recorder with custom CA");

    let (ok_status, _, ok_body) = send_raw_http1_bytes(
        recorder.local_addr(),
        Method::GET,
        "/v1/quote",
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(ok_status, 200);
    assert!(String::from_utf8_lossy(&ok_body).contains("\"price_cents\":4200"));

    let corpus = recorder.snapshot_corpus("https-live-corpus");
    recorder.shutdown();
    assert_eq!(corpus.exchanges.len(), 1);

    // 3. Replaying against HTTPS targets WITHOUT custom CA PEM must return ReplayError::Tls!
    let untrusted_replay = run_trifork_proof_live(
        &corpus,
        &base_a.https_origin(),
        &base_b.https_origin(),
        &cand_ok.https_origin(),
        &ReplayPolicyConfig::default(),
        None,
    )
    .await;
    assert!(
        matches!(untrusted_replay, Err(ReplayError::Tls(_))),
        "expected ReplayError::Tls without custom CA, got: {untrusted_replay:?}"
    );

    // 4. Tri-Fork replay WITH custom CA PEM succeeds for matching HTTPS candidate & fails for changed candidate!
    let pass_report = run_trifork_proof_live_with_tls(
        &corpus,
        &base_a.https_origin(),
        &base_b.https_origin(),
        &cand_ok.https_origin(),
        &ReplayPolicyConfig::default(),
        None,
        Some(&ca_pem_bytes),
    )
    .await
    .expect("HTTPS Tri-Fork pass");
    assert!(
        pass_report.passed,
        "expected HTTPS Tri-Fork pass: {pass_report:?}"
    );
    assert_eq!(pass_report.identical_count, 1);

    let fail_report = run_trifork_proof_live_with_tls(
        &corpus,
        &base_a.https_origin(),
        &base_b.https_origin(),
        &cand_bad.https_origin(),
        &ReplayPolicyConfig::default(),
        None,
        Some(&ca_pem_bytes),
    )
    .await
    .expect("HTTPS Tri-Fork fail");
    assert!(!fail_report.passed);
    assert_eq!(fail_report.breaking_deltas, 1);
}

#[tokio::test]
async fn stub_server_supports_https_connect_tunneling_and_fails_closed_599() {
    let req_payload = br#"{"amount":1250,"currency":"usd"}"#;
    let bin_resp = sample_protobuf_bytes();
    let mut stripe_stub = OutboundCall {
        target_origin: "https://api.stripe.com".to_string(),
        method: "POST".to_string(),
        path_and_query: "/v1/charges".to_string(),
        request_body_sha256: sha256_hex(req_payload),
        status: 201,
        response_headers: BTreeMap::from([(
            "content-type".to_string(),
            "application/x-protobuf".to_string(),
        )]),
        response_body_utf8: String::new(),
    };
    stripe_stub.set_response_body_bytes(&bin_resp);

    let stub = start_egress_stub_server("127.0.0.1:0".parse().unwrap(), vec![stripe_stub])
        .await
        .expect("start stub server");

    // Build TLS client trusting ONLY the stub server's ephemeral CA.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut roots = rustls::RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(stub.ca_cert_pem().as_bytes()) {
        roots
            .add(cert.expect("valid stub CA cert"))
            .expect("add CA");
    }
    let mut tls_cfg = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    tls_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    let connector = TlsConnector::from(Arc::new(tls_cfg));

    // Helper: open HTTP CONNECT tunnel to `api.stripe.com:443`, perform TLS handshake,
    // and execute an HTTP/1.1 request inside the TLS tunnel.
    let send_via_connect = |method: Method, path: &'static str, body: Vec<u8>| {
        let addr = stub.local_addr();
        let conn_tls = connector.clone();
        async move {
            let mut tcp = TcpStream::connect(addr).await.expect("connect stub");
            tcp.write_all(
                b"CONNECT api.stripe.com:443 HTTP/1.1\r\nHost: api.stripe.com:443\r\n\r\n",
            )
            .await
            .expect("write CONNECT");

            let mut head_buf = Vec::new();
            let mut byte = [0u8; 1];
            while !head_buf.ends_with(b"\r\n\r\n") {
                let n = tcp.read(&mut byte).await.expect("read CONNECT response");
                assert!(n > 0, "EOF before CONNECT response headers");
                head_buf.push(byte[0]);
            }
            let head_str = String::from_utf8_lossy(&head_buf);
            assert!(
                head_str.starts_with("HTTP/1.1 200"),
                "expected 200 CONNECT response, got: {head_str}"
            );

            let tls_stream = conn_tls
                .connect(ServerName::try_from("api.stripe.com").unwrap(), tcp)
                .await
                .expect("TLS handshake over CONNECT tunnel");

            let io = TokioIo::new(tls_stream);
            let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
                .await
                .expect("inner http1 handshake");
            tokio::spawn(async move {
                let _ = conn.await;
            });

            let req = Request::builder()
                .method(method)
                .uri(path)
                .header(HOST, "api.stripe.com")
                .body(Full::new(Bytes::from(body)))
                .unwrap();
            let resp = sender.send_request(req).await.expect("inner send_request");
            let status = resp.status().as_u16();
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            (status, bytes)
        }
    };

    // 1. Matched HTTPS call over CONNECT returns exact binary response bytes!
    let (st_ok, body_ok) =
        send_via_connect(Method::POST, "/v1/charges", req_payload.to_vec()).await;
    assert_eq!(st_ok, 201);
    assert_eq!(body_ok.as_ref(), bin_resp.as_slice());
    assert_eq!(stub.matched_calls(), 1);

    // 2. Unrecorded HTTPS call over CONNECT fails closed with HTTP 599!
    let (st_blocked, body_blocked) =
        send_via_connect(Method::GET, "/v1/unrecorded_secret", Vec::new()).await;
    assert_eq!(st_blocked, 599);
    assert!(String::from_utf8_lossy(&body_blocked)
        .contains("makefast_network_sealed_unrecorded_egress"));
    assert_eq!(stub.unmatched_blocked_calls(), 1);

    stub.shutdown();
}

// ---------------------------------------------------------------------------
// 3. PostgreSQL EXPLAIN (FORMAT JSON) Parser Unit Tests (Always Run)
// ---------------------------------------------------------------------------

#[test]
fn postgres_explain_json_parser_detects_seq_scan_and_bitmap_index_regressions() {
    let before_index_scan = serde_json::json!([
        {
            "Plan": {
                "Node Type": "Index Scan",
                "Scan Direction": "Forward",
                "Index Name": "idx_orders_customer_email",
                "Relation Name": "orders",
                "Alias": "orders"
            }
        }
    ]);
    let after_seq_scan = serde_json::json!([
        {
            "Plan": {
                "Node Type": "Seq Scan",
                "Relation Name": "orders",
                "Alias": "orders"
            }
        }
    ]);

    let q1 = "SELECT id, total_cents FROM orders WHERE customer_email = 'a@b.invalid'";
    let snap_before = parse_postgres_explain_json(q1, &before_index_scan).expect("parse before");
    let snap_after = parse_postgres_explain_json(q1, &after_seq_scan).expect("parse after");

    assert!(snap_before.uses_index_search);
    assert!(!snap_before.has_full_table_scan);
    assert!(!snap_after.uses_index_search);
    assert!(snap_after.has_full_table_scan);

    let regs = detect_postgres_plan_regressions(&[snap_before], &[snap_after]);
    assert_eq!(regs.len(), 1);
    assert_eq!(regs[0].regressed_tables, vec!["orders".to_string()]);

    // Nested Bitmap Heap Scan -> Bitmap Index Scan (relation only on parent node) -> Seq Scan
    let before_bitmap = serde_json::json!([
        {
            "Plan": {
                "Node Type": "Bitmap Heap Scan",
                "Relation Name": "orders",
                "Plans": [
                    {
                        "Node Type": "Bitmap Index Scan",
                        "Index Name": "idx_orders_status"
                    }
                ]
            }
        }
    ]);
    let q2 = "SELECT id FROM orders WHERE status = 'pending'";
    let b_snap = parse_postgres_explain_json(q2, &before_bitmap).expect("parse bitmap");
    let a_snap = parse_postgres_explain_json(q2, &after_seq_scan).expect("parse seq");
    assert!(b_snap.uses_index_search);
    assert!(!b_snap.has_full_table_scan);

    let bitmap_regs = detect_postgres_plan_regressions(&[b_snap], &[a_snap]);
    assert_eq!(bitmap_regs.len(), 1);
    assert_eq!(bitmap_regs[0].regressed_tables, vec!["orders".to_string()]);
}

// ---------------------------------------------------------------------------
// 4. Live PostgreSQL Migration Lock & EXPLAIN (FORMAT JSON) Prover Tests
// ---------------------------------------------------------------------------

fn find_pg_binary(name: &str) -> Option<PathBuf> {
    if let Ok(output) = Command::new("which").arg(name).output() {
        if output.status.success() {
            let p = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let candidates = [
        format!("/opt/homebrew/bin/{name}"),
        format!("/usr/local/bin/{name}"),
        format!("/usr/lib/postgresql/17/bin/{name}"),
        format!("/usr/lib/postgresql/16/bin/{name}"),
        format!("/usr/lib/postgresql/15/bin/{name}"),
    ];
    for c in candidates {
        let p = PathBuf::from(c);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn allocate_free_port() -> u16 {
    let listener = StdTcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("local_addr").port()
}

struct TempPostgresInstance {
    _dir: TempDir,
    pgdata: PathBuf,
    pg_ctl: PathBuf,
    port: u16,
}

impl TempPostgresInstance {
    fn start() -> Option<Self> {
        let initdb = find_pg_binary("initdb")?;
        let pg_ctl = find_pg_binary("pg_ctl")?;

        let dir = TempDir::new().expect("tempdir for postgres");
        let pgdata = dir.path().join("pgdata");
        let sock_dir = dir.path().join("sock");
        std::fs::create_dir_all(&sock_dir).expect("create sock dir");

        let init_out = Command::new(&initdb)
            .args(["-D"])
            .arg(&pgdata)
            .args(["-U", "postgres", "-A", "trust", "--no-instructions"])
            .output()
            .expect("run initdb");
        assert!(
            init_out.status.success(),
            "initdb failed: stdout={} stderr={}",
            String::from_utf8_lossy(&init_out.stdout),
            String::from_utf8_lossy(&init_out.stderr),
        );

        let port = allocate_free_port();
        let logfile = dir.path().join("postgres.log");
        let pg_opts = format!("-h 127.0.0.1 -p {port} -k {} -F", sock_dir.display());
        let start_out = Command::new(&pg_ctl)
            .args(["-D"])
            .arg(&pgdata)
            .args(["-l"])
            .arg(&logfile)
            .args(["-o", &pg_opts, "-w", "start"])
            .output()
            .expect("run pg_ctl start");
        assert!(
            start_out.status.success(),
            "pg_ctl start failed: stdout={} stderr={} log={}",
            String::from_utf8_lossy(&start_out.stdout),
            String::from_utf8_lossy(&start_out.stderr),
            std::fs::read_to_string(&logfile).unwrap_or_default(),
        );

        Some(Self {
            _dir: dir,
            pgdata,
            pg_ctl,
            port,
        })
    }

    fn conn_str(&self) -> String {
        format!(
            "host=127.0.0.1 port={} user=postgres dbname=postgres",
            self.port
        )
    }

    fn stop_dir(pg_ctl: &Path, pgdata: &Path) {
        let _ = Command::new(pg_ctl)
            .args(["-D"])
            .arg(pgdata)
            .args(["-m", "immediate", "stop"])
            .output();
    }
}

impl Drop for TempPostgresInstance {
    fn drop(&mut self) {
        Self::stop_dir(&self.pg_ctl, &self.pgdata);
    }
}

async fn seed_postgres_orders(conn_str: &str) {
    let (client, connection) = tokio_postgres::connect(conn_str, NoTls)
        .await
        .expect("connect to temp postgres");
    let driver = tokio::spawn(async move {
        let _ = connection.await;
    });

    client
        .batch_execute(
            "CREATE TABLE orders ( \
                 id BIGINT PRIMARY KEY, \
                 customer_email TEXT NOT NULL, \
                 status TEXT NOT NULL, \
                 total_cents BIGINT NOT NULL \
             ); \
             INSERT INTO orders (id, customer_email, status, total_cents) \
             SELECT g, 'u_' || lpad(g::text, 6, '0') || '@masked.invalid', \
                    CASE WHEN g % 5 = 0 THEN 'pending' ELSE 'settled' END, \
                    1500 + g \
             FROM generate_series(1, 5000) AS g; \
             CREATE INDEX idx_orders_customer_email ON orders (customer_email); \
             ANALYZE orders;",
        )
        .await
        .expect("seed postgres schema");

    drop(client);
    driver.abort();
}

#[tokio::test]
async fn live_postgres_migration_prover_safe_blocking_lock_timeout_and_explain_regression() {
    let Some(pg) = TempPostgresInstance::start() else {
        assert!(
            std::env::var("MAKEFAST_REQUIRE_POSTGRES").as_deref() != Ok("1"),
            "MAKEFAST_REQUIRE_POSTGRES=1 is set, but initdb/pg_ctl are not installed"
        );
        eprintln!("skipping live postgres test: initdb/pg_ctl not installed on host");
        return;
    };
    let conn_str = pg.conn_str();
    seed_postgres_orders(&conn_str).await;

    let workload = vec![
        "SELECT id, total_cents FROM orders WHERE customer_email = 'u_000042@masked.invalid'"
            .to_string(),
        "SELECT id, total_cents FROM orders WHERE status = 'pending'".to_string(),
    ];

    // Case A: Safe additive column + CREATE INDEX CONCURRENTLY passes cleanly.
    let safe_migrations = vec![(
        "20261208_01_safe_additive.sql".to_string(),
        "ALTER TABLE orders ADD COLUMN settlement_batch TEXT DEFAULT 'batch_0';\n\
         CREATE INDEX CONCURRENTLY idx_orders_status ON orders (status);"
            .to_string(),
    )];
    let safe_cfg = PostgresMigrationConfig {
        lock_timeout_ms: 2_000,
        statement_timeout_ms: 15_000,
        max_allowed_lock_ms: 500,
        concurrent_probes: 3,
        lock_poll_interval_ms: 10,
    };
    let safe_report =
        prove_postgres_migrations_under_replay(&conn_str, &safe_migrations, &workload, &safe_cfg)
            .await
            .expect("prove safe postgres migration");
    assert!(
        safe_report.passed && safe_report.db_lock_proof.passed,
        "expected safe PG migration to pass: {safe_report:?}"
    );
    assert_eq!(safe_report.engine, "postgres");
    assert_eq!(safe_report.statements_executed, 2);
    assert!(safe_report.probe_queries_executed > 0);
    assert!(safe_report.lock_timeout_failures.is_empty());
    assert!(safe_report.ddl_errors.is_empty());
    assert!(safe_report.plan_regressions.is_empty());
    assert!(safe_report.before_plans[0].uses_index_search);

    // Case B: Unsafe ACCESS EXCLUSIVE lock held beyond budget while concurrent probes run fails closed!
    let blocking_migrations = vec![(
        "20261208_02_blocking_lock.sql".to_string(),
        "BEGIN;\n\
         LOCK TABLE orders IN ACCESS EXCLUSIVE MODE;\n\
         SELECT pg_sleep(0.35);\n\
         COMMIT;"
            .to_string(),
    )];
    let strict_cfg = PostgresMigrationConfig {
        lock_timeout_ms: 2_000,
        statement_timeout_ms: 15_000,
        max_allowed_lock_ms: 100,
        concurrent_probes: 3,
        lock_poll_interval_ms: 10,
    };
    let blocking_report = prove_postgres_migrations_under_replay(
        &conn_str,
        &blocking_migrations,
        &workload,
        &strict_cfg,
    )
    .await
    .expect("prove blocking PG migration");
    assert!(
        !blocking_report.passed && !blocking_report.db_lock_proof.passed,
        "blocking ACCESS EXCLUSIVE lock MUST fail closed: {blocking_report:?}"
    );
    assert!(
        blocking_report.db_lock_proof.max_access_exclusive_ms >= 200,
        "expected measured ACCESS EXCLUSIVE >= 200ms, got: {}",
        blocking_report.db_lock_proof.max_access_exclusive_ms
    );
    assert!(
        blocking_report.db_lock_proof.blocked_queries_observed >= 1,
        "expected blocked concurrent readers to be observed: {blocking_report:?}"
    );
    assert!(
        !blocking_report.access_exclusive_observations.is_empty(),
        "expected pg_locks AccessExclusiveLock observation: {blocking_report:?}"
    );

    // Case C: Concurrent reader holding an open transaction triggers PostgreSQL lock_timeout (55P03) -> fails closed!
    let (blocker_client, blocker_conn) = tokio_postgres::connect(&conn_str, NoTls)
        .await
        .expect("connect blocker");
    let blocker_driver = tokio::spawn(async move {
        let _ = blocker_conn.await;
    });
    blocker_client
        .batch_execute("BEGIN; SELECT count(*) FROM orders;")
        .await
        .expect("hold ACCESS SHARE lock");

    let timeout_migrations = vec![(
        "20261208_03_blocked_ddl.sql".to_string(),
        "ALTER TABLE orders ADD COLUMN blocked_col TEXT;".to_string(),
    )];
    let timeout_cfg = PostgresMigrationConfig {
        lock_timeout_ms: 150,
        statement_timeout_ms: 5_000,
        max_allowed_lock_ms: 500,
        concurrent_probes: 1,
        lock_poll_interval_ms: 10,
    };
    let timeout_report = prove_postgres_migrations_under_replay(
        &conn_str,
        &timeout_migrations,
        &workload,
        &timeout_cfg,
    )
    .await
    .expect("prove lock_timeout PG migration");

    let _ = blocker_client.batch_execute("ROLLBACK;").await;
    drop(blocker_client);
    blocker_driver.abort();

    assert!(
        !timeout_report.passed && !timeout_report.db_lock_proof.passed,
        "lock_timeout MUST fail closed: {timeout_report:?}"
    );
    assert!(
        !timeout_report.lock_timeout_failures.is_empty(),
        "expected lock_timeout_failures to record 55P03: {timeout_report:?}"
    );
    assert!(timeout_report.lock_timeout_failures[0].contains("55P03"));

    // Case D: Dropping an active index causes EXPLAIN (FORMAT JSON) Index Scan -> Seq Scan regression!
    let drop_idx_migrations = vec![(
        "20261208_04_drop_email_idx.sql".to_string(),
        "DROP INDEX idx_orders_customer_email;".to_string(),
    )];
    let drop_report = prove_postgres_migrations_under_replay(
        &conn_str,
        &drop_idx_migrations,
        &[workload[0].clone()],
        &safe_cfg,
    )
    .await
    .expect("prove index-drop PG migration");
    assert!(
        !drop_report.passed && !drop_report.db_lock_proof.passed,
        "dropping an active workload index MUST fail closed: {drop_report:?}"
    );
    assert_eq!(drop_report.plan_regressions.len(), 1);
    assert_eq!(
        drop_report.plan_regressions[0].regressed_tables,
        vec!["orders".to_string()]
    );
    assert!(drop_report.before_plans[0].uses_index_search);
    assert!(drop_report.after_plans[0].has_full_table_scan);

    // Case E: Refuses unsafe `SET lock_timeout = 0` override inside migration SQL.
    let override_migrations = vec![(
        "20261208_05_disable_timeout.sql".to_string(),
        "SET lock_timeout = '0';\nALTER TABLE orders ADD COLUMN sneaky TEXT;".to_string(),
    )];
    let override_report = prove_postgres_migrations_under_replay(
        &conn_str,
        &override_migrations,
        &[workload[0].clone()],
        &safe_cfg,
    )
    .await
    .expect("prove unsafe timeout override");
    assert!(!override_report.passed);
    assert!(!override_report.ddl_errors.is_empty());
    assert!(override_report.ddl_errors[0].contains("unsafe timeout override"));

    // Brief yield to ensure background client tasks exit before TempPostgresInstance drops.
    tokio::time::sleep(Duration::from_millis(20)).await;
}
