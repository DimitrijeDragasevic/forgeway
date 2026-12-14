//! Production Cumulative E2E Test #3 (`P1 + P2 + P3` Together):
//! - `P3`: Gzipped binary `opentelemetry-proto` OTLP Protobuf `ExportTraceServiceRequest` +
//!   5-byte gRPC-framed `ExportMetricsServiceRequest` -> `TelemetryGatewayServer` -> live TLS 1.3
//!   `ClickHouseClient` (`ensure_schema` + `JSONEachRow` batch inserts) + `AlarmEngine` auto-firing +
//!   live `promql-parser` PromQL `histogram_quantile`/`rate` evaluation + 9-service `AwsEmulatorServer`
//!   (`Aes256Gcm` KMS, SSM `SecureString`, EventBridge) surviving CoW snapshot/restore.
//! - `P2`: `wasmtime` hermetic check + `flagd` JSONLogic/`sem_ver` CLI evaluation.
//! - `P1`: Live TLS 1.3 `OidcJwksVerifier` (`ES256`) + `GitHubAppCredentials` PR proof & squash merge.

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
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_cli::MakefastEngine;
use mf_control::{
    mint_es256_oidc_jwt, ControlPlaneConfig, ControlPlaneServer, JwkKey, JwkSet, OidcJwksVerifier,
    OidcTokenClaims,
};
use mf_drift::{execute_wasm_check, WasmExtensionManifest, DEFAULT_WASM_MAX_FUEL};
use mf_forge_mcp::{GitHubAppCredentials, PrApprovalRecord, PROOF_COMMENT_MARKER};
use mf_protocol::{
    sha256_hex, GateAction, ProofBundleInput, RiskLevel, SqlMigrationLintReport,
};
use mf_telemetry::{
    encode_grpc_frame, generate_service_observability, AlarmEngine, AwsEmulatorServer,
    ClickHouseClient, ClickHouseConfig, TelemetryGatewayServer, GRPC_METRICS_EXPORT_PATH,
};
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{any_value, AnyValue, KeyValue};
use opentelemetry_proto::tonic::metrics::v1::{
    metric, number_data_point, Gauge, Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics,
};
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
use tokio::net::{TcpListener, TcpStream};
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
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // magic + version
        0x01, 0x07, 0x01, 0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f, // type (i32,i32)->i32
        0x03, 0x02, 0x01, 0x00, // func 0
        0x05, 0x04, 0x01, 0x01, 0x01, 0x04, // memory 1..4 pages
        0x07, 0x12, 0x02, 0x06, b'm', b'e', b'm', b'o', b'r', b'y', 0x02, 0x00, 0x05, b'c', b'h',
        b'e', b'c', b'k', 0x00, 0x00, // export memory + check
        0x0a, 0x06, 0x01, 0x04, 0x00, 0x41, 0x01, 0x0b, // i32.const 1; end
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prod_cumulative_p3_otlp_protobuf_grpc_clickhouse_promql_aws9_and_p1_p2() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let temp = tempfile::tempdir().expect("tempdir");
    let repo_root = temp.path().join("p3-service");
    std::fs::create_dir_all(&repo_root).expect("mkdir");
    let bin = env!("CARGO_BIN_EXE_makefast");

    // 1. Initialize Makefast project `checkout-p3`
    let init = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "init",
            "--name",
            "checkout-p3",
            "--mode",
            "ask",
        ])
        .output()
        .expect("init");
    assert!(init.status.success());

    // 2. Unified TLS 1.3 HTTPS server acting as ClickHouse + OIDC IdP + GitHub App API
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

    let oidc_priv = P256SigningKey::random(&mut OsRng);
    let oidc_pub = oidc_priv.verifying_key().to_encoded_point(false);
    let es256_jwk = JwkKey {
        kty: "EC".to_string(),
        kid: Some("p3-ec".to_string()),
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

    let ch_queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let gh_merges = Arc::new(AtomicUsize::new(0));
    let ch_ref = Arc::clone(&ch_queries);
    let mg_ref = Arc::clone(&gh_merges);

    let tls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tls_port = tls_listener.local_addr().unwrap().port();
    let https_origin = format!("https://localhost:{tls_port}");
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
                        let ch_user = req
                            .headers()
                            .get("x-clickhouse-user")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        let body = req
                            .into_body()
                            .collect()
                            .await
                            .map(|c| c.to_bytes())
                            .unwrap_or_default();

                        // ClickHouse HTTPS endpoint (`POST /?database=makefast`)
                        if method == Method::POST
                            && path == "/"
                            && query.contains("database=makefast")
                        {
                            assert_eq!(ch_user, "otel_writer");
                            let sql = String::from_utf8_lossy(&body).to_string();
                            ch.lock().unwrap().push(sql);
                            return Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .body(Full::new(Bytes::new()))
                                    .unwrap(),
                            );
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
                            (Method::POST, "/app/installations/88/access_tokens") => (
                                StatusCode::CREATED,
                                json!({ "token": "ghs_p3_tok", "expires_at": "2099-01-01T00:00:00Z" }),
                            ),
                            (Method::GET, p) if p.contains("/comments") => {
                                (StatusCode::OK, json!([]))
                            }
                            (Method::POST, p) if p.contains("/comments") => (
                                StatusCode::CREATED,
                                json!({ "id": 8031, "html_url": "https://github.com/acme/p3/issues/803#issuecomment-8031" }),
                            ),
                            (Method::POST, p) if p.contains("/check-runs") => {
                                (StatusCode::CREATED, json!({ "id": 8032 }))
                            }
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

    // 3. Boot `TelemetryGatewayServer` with `AlarmEngine` + TLS 1.3 `ClickHouseClient`!
    let engine = Arc::new(MakefastEngine::open_or_default(&repo_root).unwrap());
    let ch_cfg = ClickHouseConfig::new(&https_origin, "makefast")
        .with_auth("otel_writer", "ch-secret-p3")
        .with_root_certificate_pem(ca_pem.as_bytes());
    let ch_client = Arc::new(ClickHouseClient::new(ch_cfg).unwrap());
    ch_client
        .ensure_schema()
        .await
        .expect("ClickHouse ensure_schema over TLS 1.3");

    let obs =
        generate_service_observability(engine.config(), &["checkout-p3".to_string()], 0.99, 200.0);
    let alarm_engine = Arc::new(AlarmEngine::with_rules(
        Arc::clone(engine.alarm_store()),
        obs.alert_rules,
    ));
    let gw = Arc::new(
        TelemetryGatewayServer::with_alarm_engine(
            Arc::clone(engine.telemetry_store()),
            alarm_engine,
        )
        .with_clickhouse_client(ch_client),
    );
    let gw_handle = gw
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();

    // 4. Send gzipped binary OTLP Protobuf `ExportTraceServiceRequest` (`12` spans with `500` errors + `650ms` latency)!
    let base_ns = (Utc::now().timestamp_millis() as u64) * 1_000_000;
    let mut proto_spans = Vec::new();
    for i in 0..12u64 {
        let is_err = i < 4;
        let dur_ns = if is_err { 650_000_000 } else { 25_000_000 };
        proto_spans.push(Span {
            trace_id: vec![0xAA; 16],
            span_id: vec![(i + 1) as u8; 8],
            name: "POST /v1/pay".to_string(),
            start_time_unix_nano: base_ns + i * 1_000_000,
            end_time_unix_nano: base_ns + i * 1_000_000 + dur_ns,
            attributes: vec![
                KeyValue {
                    key: "http.route".to_string(),
                    value: Some(AnyValue {
                        value: Some(any_value::Value::StringValue("/v1/pay".to_string())),
                    }),
                    ..Default::default()
                },
                KeyValue {
                    key: "http.response.status_code".to_string(),
                    value: Some(AnyValue {
                        value: Some(any_value::Value::IntValue(if is_err { 500 } else { 200 })),
                    }),
                    ..Default::default()
                },
            ],
            status: Some(Status {
                message: String::new(),
                code: if is_err {
                    OtelStatusCode::Error as i32
                } else {
                    OtelStatusCode::Ok as i32
                },
            }),
            ..Default::default()
        });
    }
    let trace_req = ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: Some(Resource {
                attributes: vec![KeyValue {
                    key: "service.name".to_string(),
                    value: Some(AnyValue {
                        value: Some(any_value::Value::StringValue("checkout-p3".to_string())),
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
    };
    let trace_proto_bytes = trace_req.encode_to_vec();
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(&trace_proto_bytes).unwrap();
    let gz_trace_bytes = gz.finish().unwrap();

    let (tr_status, _) = http_req(
        gw_handle.local_addr(),
        "POST",
        "/v1/traces",
        &[
            ("content-type", "application/x-protobuf"),
            ("content-encoding", "gzip"),
        ],
        &gz_trace_bytes,
    )
    .await;
    assert_eq!(tr_status, 200);

    // Send 5-byte gRPC-framed binary OTLP Protobuf `ExportMetricsServiceRequest`!
    let metric_req = ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics {
            resource: Some(Resource {
                attributes: vec![KeyValue {
                    key: "service.name".to_string(),
                    value: Some(AnyValue {
                        value: Some(any_value::Value::StringValue("checkout-p3".to_string())),
                    }),
                    ..Default::default()
                }],
                dropped_attributes_count: 0,
                entity_refs: Vec::new(),
            }),
            scope_metrics: vec![ScopeMetrics {
                scope: None,
                metrics: vec![Metric {
                    name: "inflight_checkouts".to_string(),
                    description: String::new(),
                    unit: "1".to_string(),
                    metadata: Vec::new(),
                    data: Some(metric::Data::Gauge(Gauge {
                        data_points: vec![NumberDataPoint {
                            time_unix_nano: base_ns + 50_000_000,
                            value: Some(number_data_point::Value::AsDouble(42.0)),
                            ..Default::default()
                        }],
                    })),
                }],
                schema_url: String::new(),
            }],
            schema_url: String::new(),
        }],
    };
    let grpc_framed_metrics = encode_grpc_frame(&metric_req.encode_to_vec()).unwrap();
    let (grpc_status, _) = http_req(
        gw_handle.local_addr(),
        "POST",
        GRPC_METRICS_EXPORT_PATH,
        &[("content-type", "application/grpc+proto")],
        &grpc_framed_metrics,
    )
    .await;
    assert_eq!(grpc_status, 200);

    // Verify ClickHouse received DDL + `otel_spans` + `otel_metrics` over TLS 1.3, AND alarms fired!
    {
        let qs = ch_queries.lock().unwrap();
        assert!(qs
            .iter()
            .any(|q| q.contains("CREATE TABLE IF NOT EXISTS otel_spans")));
        assert!(qs
            .iter()
            .any(|q| q.contains("INSERT INTO otel_spans FORMAT JSONEachRow")));
        assert!(qs
            .iter()
            .any(|q| q.contains("INSERT INTO otel_metrics FORMAT JSONEachRow")));
    }
    let active_alarms = engine.alarm_store().list_active_alarms().unwrap();
    assert!(
        !active_alarms.is_empty(),
        "OTLP Protobuf trace spike must trigger AlarmEngine"
    );

    // 5. Evaluate live `promql-parser` PromQL via BOTH `/api/v1/query` AND `makefast telemetry promql`!
    let (pq_code, pq_bytes) = http_req(
        gw_handle.local_addr(),
        "GET",
        "/api/v1/query?query=inflight_checkouts%7Bservice%3D%22checkout-p3%22%7D",
        &[],
        &[],
    )
    .await;
    assert_eq!(pq_code, 200);
    let pq_json: Value = serde_json::from_slice(&pq_bytes).unwrap();
    assert_eq!(pq_json["status"], "success");
    assert_eq!(pq_json["data"]["result"][0]["value"][1], "42");

    let cli_promql = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "telemetry",
            "promql",
            r#"histogram_quantile(0.95, sum by (le) (rate(http_request_duration_ms_bucket{service="checkout-p3"}[5m])))"#,
        ])
        .output()
        .expect("telemetry promql");
    assert!(cli_promql.status.success());
    let hist_json: Value = serde_json::from_slice(&cli_promql.stdout).unwrap();
    assert_eq!(hist_json["status"], "success");

    // 6. Boot 9-service `AwsEmulatorServer`: real `Aes256Gcm` KMS + SSM `SecureString` + CoW snapshot/restore!
    let aws_emu = Arc::new(AwsEmulatorServer::new());
    let aws_handle = Arc::clone(&aws_emu)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let (_, kms_create_body) = http_req(
        aws_handle.local_addr(),
        "POST",
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "TrentService.CreateKey"),
        ],
        b"{}",
    )
    .await;
    let kms_key_id = serde_json::from_slice::<Value>(&kms_create_body).unwrap()["KeyMetadata"]
        ["KeyId"]
        .as_str()
        .unwrap()
        .to_string();

    let (_, kms_enc_body) = http_req(
        aws_handle.local_addr(),
        "POST",
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "TrentService.Encrypt"),
        ],
        &serde_json::to_vec(&json!({
            "KeyId": kms_key_id,
            "Plaintext": BASE64_STD.encode(b"prod-db-master-key-p3"),
            "EncryptionContext": { "service": "checkout-p3" }
        }))
        .unwrap(),
    )
    .await;
    let ct_b64 = serde_json::from_slice::<Value>(&kms_enc_body).unwrap()["CiphertextBlob"]
        .as_str()
        .unwrap()
        .to_string();

    let (ssm_put_code, _) = http_req(
        aws_handle.local_addr(),
        "POST",
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "AmazonSSM.PutParameter"),
        ],
        &serde_json::to_vec(&json!({
            "Name": "/p3/stripe/secret",
            "Type": "SecureString",
            "Value": "sk_live_p3_kms_protected"
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(ssm_put_code, 200);

    let aws_snap = temp.path().join("aws-cow-snap");
    aws_emu.save_to_dir(&aws_snap).unwrap();
    let aws_restored = Arc::new(AwsEmulatorServer::open_from_dir(&aws_snap).unwrap());
    let aws_r_handle = aws_restored
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let (dec_code, dec_body) = http_req(
        aws_r_handle.local_addr(),
        "POST",
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "TrentService.Decrypt"),
        ],
        &serde_json::to_vec(&json!({
            "CiphertextBlob": ct_b64,
            "EncryptionContext": { "service": "checkout-p3" }
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(dec_code, 200);
    assert_eq!(
        BASE64_STD
            .decode(
                serde_json::from_slice::<Value>(&dec_body).unwrap()["Plaintext"]
                    .as_str()
                    .unwrap()
            )
            .unwrap(),
        b"prod-db-master-key-p3"
    );

    // 7. Combine with P2 (`wasmtime` + `flagd`) and P1 (`OidcJwksVerifier` + `GitHubAppCredentials` merge)!
    let wasm = minimal_passing_wasm();
    let wasm_out = execute_wasm_check(
        &WasmExtensionManifest {
            name: "p3-slo-guard".to_string(),
            oci_ref: "ghcr.io/acme/p3-slo-guard:v1".to_string(),
            wasm_sha256: sha256_hex(&wasm),
            capabilities: Vec::new(),
        },
        &wasm,
        b"{\"ok\":true}",
        DEFAULT_WASM_MAX_FUEL,
    )
    .unwrap();
    assert!(wasm_out.passed);

    let flags_file = temp.path().join("flags.json");
    std::fs::write(
        &flags_file,
        serde_json::to_vec(&json!({
            "flags": {
                "otel-clickhouse-dual-write": {
                    "state": "ENABLED",
                    "variants": { "on": true, "off": false },
                    "defaultVariant": "off",
                    "targeting": {
                        "if": [{ "sem_ver": [{ "var": "ver" }, ">=", "1.0.0"] }, "on", "off"]
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let flag_cli = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "rollout",
            "flagd-eval",
            flags_file.to_str().unwrap(),
            "--flag",
            "otel-clickhouse-dual-write",
            "--context",
            r#"{"ver":"1.3.0"}"#,
        ])
        .output()
        .unwrap();
    assert!(flag_cli.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&flag_cli.stdout).unwrap()["value"],
        json!(true)
    );

    // Acknowledge firing alarm, verify OIDC JWKS `/api/v1/audit`, and merge PR #803 over TLS 1.3!
    let acked = engine
        .alarm_engine()
        .acknowledge_alarm(&active_alarms[0].alarm_id, "@oncall-p3")
        .unwrap();
    engine
        .record_audit(
            mf_control::AuditSurface::Cli,
            "@oncall-p3",
            "alarm.ack",
            &acked.alarm_id,
            true,
            &json!({"service": "checkout-p3"}),
        )
        .unwrap();

    let jwks = Arc::new(
        OidcJwksVerifier::new(&https_origin, "makefast-p3-cp")
            .unwrap()
            .with_root_certificate_pem(ca_pem.as_bytes())
            .unwrap(),
    );
    let cp = Arc::new(
        ControlPlaneServer::new(
            Arc::clone(engine.job_queue()),
            engine.store_arc(),
            Arc::new(engine.cluster_job_signer()),
            ControlPlaneConfig::default(),
        )
        .with_jwks_verifier(jwks)
        .with_audit_store(Arc::clone(engine.audit_store()), engine.signer().clone()),
    );
    let cp_handle = cp
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let now = Utc::now().timestamp();
    let jwt = mint_es256_oidc_jwt(
        &oidc_priv,
        Some("p3-ec"),
        &OidcTokenClaims {
            iss: https_origin.clone(),
            sub: "oncall-p3@acme.io".to_string(),
            aud: json!("makefast-p3-cp"),
            exp: now + 600,
            iat: Some(now),
            nbf: None,
            email: None,
            roles: vec!["sre".to_string()],
        },
    )
    .unwrap();
    let (aud_code, _) = http_req(
        cp_handle.local_addr(),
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
            repo: "acme/p3".to_string(),
            pr_number: 803,
            commit_sha: "803803abcdef8038".to_string(),
            actor_handle: "@oncall-p3".to_string(),
            approved: true,
            source: "github".to_string(),
            recorded_at_utc: "2026-11-29T16:30:00Z".to_string(),
        })
        .unwrap();
    let bundle = ProofBundleInput {
        repo: "acme/p3".to_string(),
        pr_number: Some(803),
        base_commit: "ba5e80300001".to_string(),
        candidate_commit: "803803abcdef8038".to_string(),
        change_category: Some("observability".to_string()),
        environment: Some("production".to_string()),
        triggering_actor: "p3-bot".to_string(),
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
            source: "p3-telemetry-and-aws-checks".to_string(),
            passed: true,
            raised_risk: None,
            summary: "OTLP Protobuf, ClickHouse, PromQL, and AWS emulator checks passed"
                .to_string(),
        }],
    };
    let (dec, _, council, _, comment_md) = engine
        .prove_evaluate_with_council(
            bundle.clone(),
            None,
            "Enable binary OTLP Protobuf, ClickHouse dual-pipeline, PromQL, and 9-service AWS emulator",
            "Verified across P1+P2+P3",
        )
        .unwrap();
    assert!(council.passed);
    assert_eq!(dec.action, GateAction::AutoMergeAllowed);
    assert!(comment_md.starts_with(PROOF_COMMENT_MARKER));

    let gh = GitHubAppCredentials::new("887766", &gh_pem, &https_origin)
        .unwrap()
        .with_root_certificate_pem(ca_pem.as_bytes())
        .unwrap()
        .exchange_installation_token(88)
        .await
        .unwrap();
    gh.upsert_pr_proof_comment("acme/p3", 803, &comment_md)
        .await
        .unwrap();
    assert!(gh
        .merge_pull_request_if_allowed(
            "acme/p3",
            803,
            "feat(p3): OTLP Protobuf + ClickHouse (#803)",
            &dec
        )
        .await
        .unwrap());
    assert_eq!(gh_merges.load(Ordering::Relaxed), 1);

    aws_r_handle.shutdown().await;
    aws_handle.shutdown().await;
    gw_handle.shutdown().await;
    cp_handle.shutdown().await;
    tls_task.abort();
}
