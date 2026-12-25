//! Production Wave 1 (`P3`) integration test suite for `fw-telemetry`:
//! 1. Binary OTLP Protobuf (`prost` + `opentelemetry-proto` v0.33) over HTTP/Protobuf & 5-byte
//!    gRPC framing, `gzip` & `zstd` compression, and 40 MiB decompression-bomb defense (`413`).
//! 2. Real TLS 1.3 (`tokio-rustls` + `rcgen`) mock ClickHouse server verifying `ensure_schema`,
//!    live dual-pipeline `JSONEachRow` span/metric/log forwarding, SQL injection escaping, and
//!    `query_service_slo_summary`.
//! 3. Real PromQL AST evaluation (`promql-parser` v0.11) over `TelemetryStore` metrics and
//!    synthesized span RED series, `query`, `query_range`, `/api/v1/labels`, and
//!    `/api/v1/label/{name}/values` while preserving legacy `?service=...` compatibility.
//! 4. 9-service AWS Local Emulator with real `aes_gcm::Aes256Gcm` KMS (`CreateKey`, `Encrypt`,
//!    `Decrypt`, `GenerateDataKey`), Secrets Manager, SSM `SecureString`, S3 `Range` &
//!    `ListObjectsV2`, DynamoDB, IAM Query XML, EventBridge, and CoW `save_to_dir` /
//!    `open_from_dir` preserving encrypted secrets across snapshots.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io::Write;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use bytes::Bytes;
use flate2::write::GzEncoder;
use flate2::Compression;
use fw_telemetry::{
    escape_clickhouse_string_literal, validate_clickhouse_identifier, AwsEmulatorServer,
    ClickHouseClient, ClickHouseConfig, TelemetryGatewayServer, TelemetryQueryResponse,
    TelemetryStore, GRPC_LOGS_EXPORT_PATH, GRPC_METRICS_EXPORT_PATH, GRPC_TRACE_EXPORT_PATH,
};
use http::header::{CONNECTION, CONTENT_TYPE, HOST};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use opentelemetry_proto::tonic::collector::logs::v1::{
    ExportLogsServiceRequest, ExportLogsServiceResponse,
};
use opentelemetry_proto::tonic::collector::metrics::v1::{
    ExportMetricsServiceRequest, ExportMetricsServiceResponse,
};
use opentelemetry_proto::tonic::collector::trace::v1::{
    ExportTraceServiceRequest, ExportTraceServiceResponse,
};
use opentelemetry_proto::tonic::common::v1::{any_value, AnyValue, InstrumentationScope, KeyValue};
use opentelemetry_proto::tonic::logs::v1::{LogRecord as ProtoLogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::metrics::v1::{
    metric, number_data_point, Gauge, Histogram, HistogramDataPoint, Metric, NumberDataPoint,
    ResourceMetrics, ScopeMetrics, Sum,
};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{
    status, ResourceSpans, ScopeSpans, Span as ProtoSpan, Status as ProtoStatus,
};
use prost::Message;
use rcgen::generate_simple_self_signed;
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

struct RawHttpReply {
    status: u16,
    headers: BTreeMap<String, String>,
    body: Bytes,
}

async fn send_http_request(
    addr: SocketAddr,
    method: Method,
    path_and_query: &str,
    headers: &[(&str, &str)],
    body: impl Into<Bytes>,
) -> RawHttpReply {
    let stream = TcpStream::connect(addr)
        .await
        .expect("connect to local HTTP server");
    let _ = stream.set_nodelay(true);
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("HTTP/1.1 handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let mut builder = Request::builder()
        .method(method)
        .uri(path_and_query)
        .header(HOST, addr.to_string())
        .header(CONNECTION, "close");

    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }

    let req = builder.body(Full::new(body.into())).expect("build request");
    let resp = sender.send_request(req).await.expect("send HTTP request");

    let status = resp.status().as_u16();
    let mut hdr_map = BTreeMap::new();
    for (name, val) in resp.headers() {
        hdr_map.insert(
            name.as_str().to_ascii_lowercase(),
            String::from_utf8_lossy(val.as_bytes()).into_owned(),
        );
    }
    let body_bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();

    RawHttpReply {
        status,
        headers: hdr_map,
        body: body_bytes,
    }
}

fn kv_str(key: &str, val: &str) -> KeyValue {
    KeyValue {
        key: key.to_string(),
        value: Some(AnyValue {
            value: Some(any_value::Value::StringValue(val.to_string())),
        }),
        key_strindex: 0,
    }
}

fn kv_int(key: &str, val: i64) -> KeyValue {
    KeyValue {
        key: key.to_string(),
        value: Some(AnyValue {
            value: Some(any_value::Value::IntValue(val)),
        }),
        key_strindex: 0,
    }
}

fn gzip_compress(raw: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(raw).expect("gzip write");
    encoder.finish().expect("gzip finish")
}

fn zstd_compress(raw: &[u8]) -> Vec<u8> {
    zstd::stream::encode_all(raw, 1).expect("zstd encode")
}

fn build_grpc_frame(compressed_flag: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(compressed_flag);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn parse_single_grpc_frame(raw: &[u8]) -> &[u8] {
    assert!(raw.len() >= 5, "expected at least 5-byte gRPC header");
    assert_eq!(raw[0], 0, "expected uncompressed response gRPC frame");
    let len = u32::from_be_bytes([raw[1], raw[2], raw[3], raw[4]]) as usize;
    assert_eq!(raw.len(), 5 + len);
    &raw[5..]
}

fn percent_encode_query(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() * 2);
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 1. Binary OTLP Protobuf + Gzip/Zstd + gRPC Framing + Bomb Defense (413)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn otlp_protobuf_http_and_grpc_compression_and_bomb_protection() {
    let store = Arc::new(TelemetryStore::open_in_memory().expect("in-memory store"));
    let gateway = Arc::new(TelemetryGatewayServer::new(Arc::clone(&store)));
    let handle = gateway
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start gateway");
    let addr = handle.local_addr();

    // A. Build ExportTraceServiceRequest binary Protobuf -> gzip -> HTTP/Protobuf POST /v1/traces
    let trace_req_http = ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: Some(Resource {
                attributes: vec![
                    kv_str("service.name", "billing-svc"),
                    kv_str("deployment.environment", "production"),
                ],
                dropped_attributes_count: 0,
                entity_refs: vec![],
            }),
            scope_spans: vec![ScopeSpans {
                scope: Some(InstrumentationScope {
                    name: "otel-rust".to_string(),
                    version: "0.33.0".to_string(),
                    attributes: vec![kv_str("otel.scope", "http-server")],
                    dropped_attributes_count: 0,
                }),
                spans: vec![
                    ProtoSpan {
                        trace_id: vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
                        span_id: vec![1, 2, 3, 4, 5, 6, 7, 8],
                        name: "POST /v1/invoices".to_string(),
                        start_time_unix_nano: 1_700_000_000_000_000_000,
                        end_time_unix_nano: 1_700_000_000_045_000_000, // 45 ms
                        attributes: vec![
                            kv_str("http.route", "/v1/invoices"),
                            kv_int("http.response.status_code", 200),
                        ],
                        status: Some(ProtoStatus {
                            message: String::new(),
                            code: status::StatusCode::Ok as i32,
                        }),
                        ..Default::default()
                    },
                    ProtoSpan {
                        trace_id: vec![15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0],
                        span_id: vec![8, 7, 6, 5, 4, 3, 2, 1],
                        name: "POST /v1/invoices".to_string(),
                        start_time_unix_nano: 1_700_000_001_000_000_000,
                        end_time_unix_nano: 1_700_000_001_320_000_000, // 320 ms
                        attributes: vec![
                            kv_str("http.route", "/v1/invoices"),
                            kv_int("http.response.status_code", 503),
                        ],
                        status: Some(ProtoStatus {
                            message: "upstream unavailable".to_string(),
                            code: status::StatusCode::Error as i32,
                        }),
                        ..Default::default()
                    },
                ],
                schema_url: String::new(),
            }],
            schema_url: String::new(),
        }],
    };
    let trace_proto_bytes = trace_req_http.encode_to_vec();
    let trace_gzip_bytes = gzip_compress(&trace_proto_bytes);

    let http_trace_resp = send_http_request(
        addr,
        Method::POST,
        "/v1/traces",
        &[
            ("content-type", "application/x-protobuf"),
            ("content-encoding", "gzip"),
        ],
        trace_gzip_bytes,
    )
    .await;
    assert_eq!(http_trace_resp.status, 200);
    assert_eq!(
        http_trace_resp
            .headers
            .get("content-type")
            .map(String::as_str),
        Some("application/x-protobuf")
    );
    let decoded_trace_resp = ExportTraceServiceResponse::decode(http_trace_resp.body.as_ref())
        .expect("valid ExportTraceServiceResponse protobuf");
    assert!(decoded_trace_resp.partial_success.is_none());

    // B. Send additional trace via gRPC framing with zstd-compressed gRPC frame (`compressed_flag = 1`)
    let grpc_trace_req = ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: Some(Resource {
                attributes: vec![kv_str("service.name", "billing-svc")],
                dropped_attributes_count: 0,
                entity_refs: vec![],
            }),
            scope_spans: vec![ScopeSpans {
                scope: None,
                spans: vec![ProtoSpan {
                    trace_id: vec![9; 16],
                    span_id: vec![9; 8],
                    name: "GET /v1/invoices".to_string(),
                    start_time_unix_nano: 1_700_000_002_000_000_000,
                    end_time_unix_nano: 1_700_000_002_015_000_000,
                    attributes: vec![
                        kv_str("http.route", "/v1/invoices"),
                        kv_int("http.response.status_code", 200),
                    ],
                    status: Some(ProtoStatus {
                        message: String::new(),
                        code: status::StatusCode::Ok as i32,
                    }),
                    ..Default::default()
                }],
                schema_url: String::new(),
            }],
            schema_url: String::new(),
        }],
    };
    let zstd_frame_payload = zstd_compress(&grpc_trace_req.encode_to_vec());
    let grpc_trace_body = build_grpc_frame(1, &zstd_frame_payload);
    let grpc_trace_resp = send_http_request(
        addr,
        Method::POST,
        GRPC_TRACE_EXPORT_PATH,
        &[
            ("content-type", "application/grpc+proto"),
            ("grpc-encoding", "zstd"),
        ],
        grpc_trace_body,
    )
    .await;
    assert_eq!(grpc_trace_resp.status, 200);
    assert_eq!(
        grpc_trace_resp
            .headers
            .get("grpc-status")
            .map(String::as_str),
        Some("0")
    );
    let unframed_trace_resp = parse_single_grpc_frame(&grpc_trace_resp.body);
    let _ = ExportTraceServiceResponse::decode(unframed_trace_resp)
        .expect("valid gRPC ExportTraceServiceResponse");

    let stored_spans = store.list_spans("billing-svc", 10).unwrap();
    assert_eq!(stored_spans.len(), 3);
    let prod_span = stored_spans
        .iter()
        .find(|s| s.status_code == 503)
        .expect("503 span");
    assert!(prod_span.is_error);
    assert!((prod_span.duration_ms - 320.0).abs() < 1e-6);
    assert_eq!(
        prod_span
            .attributes
            .get("deployment.environment")
            .map(String::as_str),
        Some("production")
    );

    // C. Build ExportMetricsServiceRequest (Gauge + Sum + Histogram) -> zstd HTTP/Protobuf AND gRPC
    let metrics_req = ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics {
            resource: Some(Resource {
                attributes: vec![
                    kv_str("service.name", "billing-svc"),
                    kv_str("region", "us-east-1"),
                ],
                dropped_attributes_count: 0,
                entity_refs: vec![],
            }),
            scope_metrics: vec![ScopeMetrics {
                scope: None,
                metrics: vec![
                    Metric {
                        name: "inflight_jobs".to_string(),
                        description: "Active billing jobs".to_string(),
                        unit: "1".to_string(),
                        metadata: vec![],
                        data: Some(metric::Data::Gauge(Gauge {
                            data_points: vec![NumberDataPoint {
                                attributes: vec![kv_str("queue", "priority")],
                                start_time_unix_nano: 0,
                                time_unix_nano: 1_700_000_005_000_000_000,
                                exemplars: vec![],
                                flags: 0,
                                value: Some(number_data_point::Value::AsInt(12)),
                            }],
                        })),
                    },
                    Metric {
                        name: "billed_cents_total".to_string(),
                        description: "Cumulative billed cents".to_string(),
                        unit: "cents".to_string(),
                        metadata: vec![],
                        data: Some(metric::Data::Sum(Sum {
                            data_points: vec![NumberDataPoint {
                                attributes: vec![kv_str("currency", "USD")],
                                start_time_unix_nano: 1_700_000_000_000_000_000,
                                time_unix_nano: 1_700_000_005_000_000_000,
                                exemplars: vec![],
                                flags: 0,
                                value: Some(number_data_point::Value::AsDouble(45_900.0)),
                            }],
                            aggregation_temporality: 2,
                            is_monotonic: true,
                        })),
                    },
                    Metric {
                        name: "db_query_duration_ms".to_string(),
                        description: "DB query histogram".to_string(),
                        unit: "ms".to_string(),
                        metadata: vec![],
                        data: Some(metric::Data::Histogram(Histogram {
                            data_points: vec![HistogramDataPoint {
                                attributes: vec![kv_str("op", "insert_invoice")],
                                start_time_unix_nano: 1_700_000_000_000_000_000,
                                time_unix_nano: 1_700_000_005_000_000_000,
                                count: 10,
                                sum: Some(420.0),
                                bucket_counts: vec![3, 5, 2],
                                explicit_bounds: vec![10.0, 50.0],
                                exemplars: vec![],
                                flags: 0,
                                min: Some(2.0),
                                max: Some(95.0),
                            }],
                            aggregation_temporality: 2,
                        })),
                    },
                ],
                schema_url: String::new(),
            }],
            schema_url: String::new(),
        }],
    };
    let metrics_zstd = zstd_compress(&metrics_req.encode_to_vec());
    let http_metrics_resp = send_http_request(
        addr,
        Method::POST,
        "/v1/metrics",
        &[
            ("content-type", "application/x-protobuf"),
            ("content-encoding", "zstd"),
        ],
        metrics_zstd,
    )
    .await;
    assert_eq!(http_metrics_resp.status, 200);
    let _ = ExportMetricsServiceResponse::decode(http_metrics_resp.body.as_ref())
        .expect("valid ExportMetricsServiceResponse");

    // Verify Gauge, Sum, and Histogram cumulative buckets + resource/dp attributes in TelemetryStore
    let gauge_pts = store
        .metric_series("billing-svc", "inflight_jobs", 10)
        .unwrap();
    assert_eq!(gauge_pts.len(), 1);
    assert_eq!(gauge_pts[0].value, 12.0);
    assert_eq!(
        gauge_pts[0].labels.get("region").map(String::as_str),
        Some("us-east-1")
    );
    assert_eq!(
        gauge_pts[0].labels.get("queue").map(String::as_str),
        Some("priority")
    );

    let hist_buckets = store
        .metric_series("billing-svc", "db_query_duration_ms_bucket", 10)
        .unwrap();
    assert_eq!(hist_buckets.len(), 3); // le=10 (3), le=50 (8), le=+Inf (10)
    let inf_bucket = hist_buckets
        .iter()
        .find(|b| b.labels.get("le").map(String::as_str) == Some("+Inf"))
        .expect("+Inf bucket");
    assert_eq!(inf_bucket.value, 10.0);
    assert_eq!(
        inf_bucket.labels.get("op").map(String::as_str),
        Some("insert_invoice")
    );

    // Also send Metrics via gRPC uncompressed 5-byte frame
    let grpc_metrics_resp = send_http_request(
        addr,
        Method::POST,
        GRPC_METRICS_EXPORT_PATH,
        &[("content-type", "application/grpc")],
        build_grpc_frame(0, &metrics_req.encode_to_vec()),
    )
    .await;
    assert_eq!(grpc_metrics_resp.status, 200);
    assert_eq!(
        grpc_metrics_resp
            .headers
            .get("grpc-status")
            .map(String::as_str),
        Some("0")
    );
    let _ = ExportMetricsServiceResponse::decode(parse_single_grpc_frame(&grpc_metrics_resp.body))
        .expect("valid gRPC ExportMetricsServiceResponse");

    // D. Build ExportLogsServiceRequest -> send over HTTP/Protobuf AND gRPC
    let logs_req = ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: Some(Resource {
                attributes: vec![kv_str("service.name", "billing-svc")],
                dropped_attributes_count: 0,
                entity_refs: vec![],
            }),
            scope_logs: vec![ScopeLogs {
                scope: None,
                log_records: vec![ProtoLogRecord {
                    time_unix_nano: 1_700_000_006_000_000_000,
                    observed_time_unix_nano: 1_700_000_006_000_000_000,
                    severity_number: 17, // ERROR
                    severity_text: String::new(),
                    body: Some(AnyValue {
                        value: Some(any_value::Value::StringValue(
                            "stripe charge retries exhausted".to_string(),
                        )),
                    }),
                    attributes: vec![kv_str("invoice_id", "inv_991")],
                    dropped_attributes_count: 0,
                    flags: 0,
                    trace_id: vec![15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0],
                    span_id: vec![8, 7, 6, 5, 4, 3, 2, 1],
                    event_name: String::new(),
                }],
                schema_url: String::new(),
            }],
            schema_url: String::new(),
        }],
    };
    let http_logs_resp = send_http_request(
        addr,
        Method::POST,
        "/v1/logs",
        &[("content-type", "application/x-protobuf")],
        logs_req.encode_to_vec(),
    )
    .await;
    assert_eq!(http_logs_resp.status, 200);
    let _ = ExportLogsServiceResponse::decode(http_logs_resp.body.as_ref())
        .expect("valid ExportLogsServiceResponse");

    let grpc_logs_resp = send_http_request(
        addr,
        Method::POST,
        GRPC_LOGS_EXPORT_PATH,
        &[
            ("content-type", "application/grpc+proto"),
            ("grpc-encoding", "gzip"),
        ],
        build_grpc_frame(1, &gzip_compress(&logs_req.encode_to_vec())),
    )
    .await;
    assert_eq!(grpc_logs_resp.status, 200);
    assert_eq!(
        grpc_logs_resp
            .headers
            .get("grpc-status")
            .map(String::as_str),
        Some("0")
    );
    let _ = ExportLogsServiceResponse::decode(parse_single_grpc_frame(&grpc_logs_resp.body))
        .expect("valid gRPC ExportLogsServiceResponse");

    let stored_logs = store.list_logs("billing-svc", 10).unwrap();
    assert_eq!(stored_logs.len(), 2);
    assert_eq!(stored_logs[0].severity_text, "ERROR");
    assert_eq!(stored_logs[0].body, "stripe charge retries exhausted");
    assert_eq!(
        stored_logs[0]
            .attributes
            .get("invoice_id")
            .map(String::as_str),
        Some("inv_991")
    );

    // E. Decompression Bomb Defense: 40 MiB of zeros (> 32 MiB MAX_OTLP_DECOMPRESSED_BYTES)
    let raw_40_mib = vec![0u8; 40 * 1024 * 1024];
    let gzip_bomb = {
        let mut enc = GzEncoder::new(Vec::new(), Compression::best());
        enc.write_all(&raw_40_mib).expect("gzip bomb write");
        enc.finish().expect("gzip bomb finish")
    };
    let zstd_bomb = zstd_compress(&raw_40_mib);
    assert!(
        gzip_bomb.len() < 64 * 1024 && zstd_bomb.len() < 16 * 1024,
        "40 MiB zeros must compress down to a few KB (gzip={}, zstd={})",
        gzip_bomb.len(),
        zstd_bomb.len()
    );

    let bomb_http_gzip = send_http_request(
        addr,
        Method::POST,
        "/v1/traces",
        &[
            ("content-type", "application/x-protobuf"),
            ("content-encoding", "gzip"),
        ],
        gzip_bomb.clone(),
    )
    .await;
    assert_eq!(bomb_http_gzip.status, 413);

    let bomb_http_zstd = send_http_request(
        addr,
        Method::POST,
        "/v1/metrics",
        &[
            ("content-type", "application/x-protobuf"),
            ("content-encoding", "zstd"),
        ],
        zstd_bomb.clone(),
    )
    .await;
    assert_eq!(bomb_http_zstd.status, 413);

    let bomb_grpc_zstd = send_http_request(
        addr,
        Method::POST,
        GRPC_TRACE_EXPORT_PATH,
        &[
            ("content-type", "application/grpc+proto"),
            ("grpc-encoding", "zstd"),
        ],
        build_grpc_frame(1, &zstd_bomb),
    )
    .await;
    assert_eq!(bomb_grpc_zstd.status, 413);

    handle.shutdown().await;
}

// ---------------------------------------------------------------------------
// 2. Real TLS 1.3 (`tokio-rustls` + `rcgen`) Mock ClickHouse & Dual Pipeline
// ---------------------------------------------------------------------------

#[derive(Default)]
struct MockClickHouseState {
    ddl_statements: Vec<String>,
    span_rows: Vec<Value>,
    metric_rows: Vec<Value>,
    log_rows: Vec<Value>,
    last_select_sql: Option<String>,
    observed_databases: Vec<String>,
    observed_users: Vec<String>,
}

fn percentile_sorted(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((q * (sorted.len() as f64)).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[idx]
}

#[tokio::test]
async fn tls13_clickhouse_client_dual_pipeline_and_slo_query_end_to_end() {
    let _ = rustls::crypto::ring::default_provider().install_default();

    // Generate self-signed X.509 certificate valid for `localhost`
    let certified = generate_simple_self_signed(vec!["localhost".to_string()]).expect("rcgen cert");
    let cert_pem = certified.cert.pem();
    let cert_der = certified.cert.der().clone();
    let key_der =
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(certified.key_pair.serialize_der()));

    let mut tls_server_cfg =
        rustls::ServerConfig::builder_with_protocol_versions(&[&rustls::version::TLS13])
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], key_der)
            .expect("TLS 1.3 ServerConfig");
    tls_server_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    let tls_acceptor = TlsAcceptor::from(Arc::new(tls_server_cfg));

    let ch_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock ClickHouse TLS listener");
    let ch_port = ch_listener.local_addr().unwrap().port();
    let ch_state = Arc::new(Mutex::new(MockClickHouseState::default()));
    let ch_state_srv = Arc::clone(&ch_state);
    let (ch_stop_tx, mut ch_stop_rx) = tokio::sync::oneshot::channel::<()>();

    let ch_server_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut ch_stop_rx => break,
                accepted = ch_listener.accept() => {
                    let Ok((tcp, _)) = accepted else { continue; };
                    let acceptor = tls_acceptor.clone();
                    let state = Arc::clone(&ch_state_srv);
                    tokio::spawn(async move {
                        let Ok(tls_stream) = acceptor.accept(tcp).await else {
                            return;
                        };
                        // Verify negotiated protocol is strictly TLS 1.3!
                        assert_eq!(
                            tls_stream.get_ref().1.protocol_version(),
                            Some(rustls::ProtocolVersion::TLSv1_3)
                        );
                        let io = TokioIo::new(tls_stream);
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let state = Arc::clone(&state);
                            async move {
                                let db_param = req
                                    .uri()
                                    .query()
                                    .and_then(|q| q.strip_prefix("database="))
                                    .unwrap_or("")
                                    .to_string();
                                let ch_user = req
                                    .headers()
                                    .get("x-clickhouse-user")
                                    .and_then(|v| v.to_str().ok())
                                    .unwrap_or("")
                                    .to_string();
                                let ch_key = req
                                    .headers()
                                    .get("x-clickhouse-key")
                                    .and_then(|v| v.to_str().ok())
                                    .unwrap_or("")
                                    .to_string();
                                if ch_user != "fw_writer" || ch_key != "s3cret-ch-key" {
                                    return Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::UNAUTHORIZED)
                                            .body(Full::new(Bytes::from_static(b"unauthorized")))
                                            .unwrap(),
                                    );
                                }

                                let raw_bytes = req
                                    .into_body()
                                    .collect()
                                    .await
                                    .expect("collect ch body")
                                    .to_bytes();
                                let sql_body = String::from_utf8(raw_bytes.to_vec()).unwrap();

                                let mut guard = state.lock().unwrap();
                                guard.observed_databases.push(db_param);
                                guard.observed_users.push(ch_user);

                                if sql_body.trim_start().starts_with("CREATE TABLE") {
                                    guard.ddl_statements.push(sql_body);
                                    return Ok(Response::builder()
                                        .status(StatusCode::OK)
                                        .body(Full::new(Bytes::new()))
                                        .unwrap());
                                }

                                if let Some(rest) = sql_body
                                    .strip_prefix("INSERT INTO otel_spans FORMAT JSONEachRow\n")
                                {
                                    for line in rest.lines().filter(|l| !l.trim().is_empty()) {
                                        guard.span_rows.push(serde_json::from_str(line).unwrap());
                                    }
                                    return Ok(Response::builder()
                                        .status(StatusCode::OK)
                                        .body(Full::new(Bytes::new()))
                                        .unwrap());
                                }

                                if let Some(rest) = sql_body
                                    .strip_prefix("INSERT INTO otel_metrics FORMAT JSONEachRow\n")
                                {
                                    for line in rest.lines().filter(|l| !l.trim().is_empty()) {
                                        guard.metric_rows.push(serde_json::from_str(line).unwrap());
                                    }
                                    return Ok(Response::builder()
                                        .status(StatusCode::OK)
                                        .body(Full::new(Bytes::new()))
                                        .unwrap());
                                }

                                if let Some(rest) = sql_body
                                    .strip_prefix("INSERT INTO otel_logs FORMAT JSONEachRow\n")
                                {
                                    for line in rest.lines().filter(|l| !l.trim().is_empty()) {
                                        guard.log_rows.push(serde_json::from_str(line).unwrap());
                                    }
                                    return Ok(Response::builder()
                                        .status(StatusCode::OK)
                                        .body(Full::new(Bytes::new()))
                                        .unwrap());
                                }

                                if sql_body.trim_start().starts_with("SELECT") {
                                    guard.last_select_sql = Some(sql_body.clone());
                                    // Filter stored span rows matching the service literal
                                    let matching: Vec<&Value> = guard
                                        .span_rows
                                        .iter()
                                        .filter(|r| {
                                            let svc = r["service_name"].as_str().unwrap_or("");
                                            sql_body.contains(&format!("'{svc}'"))
                                        })
                                        .collect();
                                    let total = matching.len() as u64;
                                    let errors = matching
                                        .iter()
                                        .filter(|r| r["is_error"].as_u64() == Some(1))
                                        .count()
                                        as u64;
                                    let mut durs: Vec<f64> = matching
                                        .iter()
                                        .filter_map(|r| r["duration_ms"].as_f64())
                                        .collect();
                                    durs.sort_by(|a, b| a.total_cmp(b));
                                    let mut route_counts: BTreeMap<String, usize> = BTreeMap::new();
                                    for r in &matching {
                                        if r["is_error"].as_u64() == Some(1) {
                                            if let Some(rt) = r["http_route"].as_str() {
                                                *route_counts.entry(rt.to_string()).or_default() +=
                                                    1;
                                            }
                                        }
                                    }
                                    let top_routes: Vec<String> = route_counts
                                        .into_iter()
                                        .max_by_key(|(_, c)| *c)
                                        .map(|(rt, _)| vec![rt])
                                        .unwrap_or_default();

                                    let row_json = json!({
                                        "total_spans": total.to_string(),
                                        "error_spans": errors.to_string(),
                                        "p50_ms": percentile_sorted(&durs, 0.50),
                                        "p95_ms": percentile_sorted(&durs, 0.95),
                                        "p99_ms": percentile_sorted(&durs, 0.99),
                                        "top_failing_routes": top_routes,
                                    });
                                    let mut body = serde_json::to_string(&row_json).unwrap();
                                    body.push('\n');
                                    return Ok(Response::builder()
                                        .status(StatusCode::OK)
                                        .header(CONTENT_TYPE, "application/json")
                                        .body(Full::new(Bytes::from(body)))
                                        .unwrap());
                                }

                                Ok(Response::builder()
                                    .status(StatusCode::BAD_REQUEST)
                                    .body(Full::new(Bytes::from("unexpected SQL")))
                                    .unwrap())
                            }
                        });
                        let _ = http1::Builder::new().serve_connection(io, svc).await;
                    });
                }
            }
        }
    });

    // Build ClickHouseClient over TLS 1.3 using `.with_root_certificate_pem`
    let ch_cfg = ClickHouseConfig::new(format!("https://localhost:{ch_port}"), "forgeway_prod")
        .with_root_certificate_pem(cert_pem.as_bytes())
        .with_auth("fw_writer", "s3cret-ch-key");
    let ch_client = Arc::new(ClickHouseClient::new(ch_cfg).expect("build ClickHouseClient"));

    // 1. Verify `ensure_schema` executes all 3 MergeTree DDL statements
    ch_client.ensure_schema().await.expect("ensure_schema");
    {
        let guard = ch_state.lock().unwrap();
        assert_eq!(guard.ddl_statements.len(), 3);
        assert!(guard.ddl_statements[0].contains("CREATE TABLE IF NOT EXISTS otel_spans"));
        assert!(guard.ddl_statements[1].contains("CREATE TABLE IF NOT EXISTS otel_metrics"));
        assert!(guard.ddl_statements[2].contains("CREATE TABLE IF NOT EXISTS otel_logs"));
        assert!(guard
            .observed_databases
            .iter()
            .all(|db| db == "forgeway_prod"));
    }

    // 2. Attach ClickHouseClient to TelemetryGatewayServer for live dual-pipeline forwarding
    let store = Arc::new(TelemetryStore::open_in_memory().unwrap());
    let gateway = Arc::new(
        TelemetryGatewayServer::new(Arc::clone(&store))
            .with_clickhouse_client(Arc::clone(&ch_client)),
    );
    let gw_handle = gateway
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start dual-pipeline gateway");
    let gw_addr = gw_handle.local_addr();

    // Send OTLP Protobuf spans (4 healthy + 1 failing 502 on `/api/checkout`)
    let mut proto_spans = Vec::new();
    for i in 0..5u64 {
        let is_err = i == 4;
        let dur_ms = if is_err { 480 } else { 20 + i * 10 };
        proto_spans.push(ProtoSpan {
            trace_id: vec![(i + 1) as u8; 16],
            span_id: vec![(i + 1) as u8; 8],
            name: "POST /api/checkout".to_string(),
            start_time_unix_nano: 1_700_010_000_000_000_000 + i * 1_000_000_000,
            end_time_unix_nano: 1_700_010_000_000_000_000 + i * 1_000_000_000 + dur_ms * 1_000_000,
            attributes: vec![
                kv_str("http.route", "/api/checkout"),
                kv_int("http.response.status_code", if is_err { 502 } else { 200 }),
            ],
            status: Some(ProtoStatus {
                message: String::new(),
                code: if is_err { 2 } else { 1 },
            }),
            ..Default::default()
        });
    }
    let trace_req = ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: Some(Resource {
                attributes: vec![kv_str("service.name", "checkout-prod")],
                dropped_attributes_count: 0,
                entity_refs: vec![],
            }),
            scope_spans: vec![ScopeSpans {
                scope: None,
                spans: proto_spans,
                schema_url: String::new(),
            }],
            schema_url: String::new(),
        }],
    };
    let resp_traces = send_http_request(
        gw_addr,
        Method::POST,
        "/v1/traces",
        &[("content-type", "application/x-protobuf")],
        trace_req.encode_to_vec(),
    )
    .await;
    assert_eq!(resp_traces.status, 200);

    // Send Prometheus metrics & OTLP JSON logs through gateway -> both local SQLite AND ClickHouse!
    let resp_prom = send_http_request(
        gw_addr,
        Method::POST,
        "/v1/prometheus/ingest?service=checkout-prod",
        &[("content-type", "text/plain")],
        "worker_saturation_ratio{pool=\"checkout\"} 0.72 1700010005000\n",
    )
    .await;
    assert_eq!(resp_prom.status, 200);

    let resp_logs = send_http_request(
        gw_addr,
        Method::POST,
        "/v1/logs",
        &[("content-type", "application/json")],
        serde_json::to_vec(&json!([{
            "service_name": "checkout-prod",
            "severity_text": "ERROR",
            "body": "gateway 502 from payment processor"
        }]))
        .unwrap(),
    )
    .await;
    assert_eq!(resp_logs.status, 200);

    // Verify both local store AND mock ClickHouse received every span, metric, and log!
    assert_eq!(store.list_spans("checkout-prod", 10).unwrap().len(), 5);
    assert_eq!(
        store
            .metric_series("checkout-prod", "worker_saturation_ratio", 10)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(store.list_logs("checkout-prod", 10).unwrap().len(), 1);

    {
        let guard = ch_state.lock().unwrap();
        assert_eq!(guard.span_rows.len(), 5);
        assert_eq!(guard.metric_rows.len(), 1);
        assert_eq!(guard.log_rows.len(), 1);
    }

    // 3. Query SLO summary from ClickHouse (`quantileTDigest` + strict SQL literal escaping)
    let slo = ch_client
        .query_service_slo_summary("checkout-prod", 300)
        .await
        .expect("query_service_slo_summary");
    assert_eq!(slo.service_name, "checkout-prod");
    assert_eq!(slo.total_spans, 5);
    assert_eq!(slo.error_spans, 1);
    assert!((slo.error_rate - 0.20).abs() < 1e-9);
    assert_eq!(slo.top_failing_route.as_deref(), Some("/api/checkout"));
    assert!(slo.p99_ms >= 480.0);
    assert!(slo.p50_ms >= 30.0 && slo.p50_ms <= 50.0);

    {
        let guard = ch_state.lock().unwrap();
        let sql = guard.last_select_sql.as_ref().expect("recorded SELECT SQL");
        assert!(sql.contains("quantileTDigest(0.50)(duration_ms)"));
        assert!(sql.contains("quantileTDigest(0.95)(duration_ms)"));
        assert!(sql.contains("quantileTDigest(0.99)(duration_ms)"));
        assert!(sql.contains("countIf(is_error = 1)"));
        assert!(sql.contains("FORMAT JSONEachRow"));
    }

    // Verify SQL identifier/literal injection guards
    assert!(validate_clickhouse_identifier("bad;DROP TABLE otel_spans").is_err());
    assert_eq!(
        escape_clickhouse_string_literal("svc' OR '1'='1").unwrap(),
        "'svc\\' OR \\'1\\'=\\'1'"
    );

    gw_handle.shutdown().await;
    let _ = ch_stop_tx.send(());
    let _ = ch_server_task.await;
}

// ---------------------------------------------------------------------------
// 3. Real PromQL Engine (`promql-parser` v0.11) + Prometheus HTTP API v1
// ---------------------------------------------------------------------------

#[tokio::test]
async fn promql_engine_complex_queries_synthesized_red_matrix_and_labels() {
    let store = Arc::new(TelemetryStore::open_in_memory().unwrap());
    let gateway = Arc::new(TelemetryGatewayServer::new(Arc::clone(&store)));
    let handle = gateway
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start gateway");
    let addr = handle.local_addr();

    // 1. Ingest explicit counter & histogram scrapes across [1_700_000_000s .. 1_700_000_300s]
    let prom_batch = "\
http_requests_total{service=\"edge-proxy\",status=\"200\",instance=\"i-1\"} 100 1700000000000
http_requests_total{service=\"edge-proxy\",status=\"503\",instance=\"i-1\"} 10 1700000000000
http_requests_total{service=\"edge-proxy\",status=\"200\",instance=\"i-2\"} 50 1700000000000
http_requests_total{service=\"edge-proxy\",status=\"500\",instance=\"i-2\"} 5 1700000000000
http_requests_total{service=\"edge-proxy\",status=\"200\",instance=\"i-1\"} 170 1700000300000
http_requests_total{service=\"edge-proxy\",status=\"503\",instance=\"i-1\"} 25 1700000300000
http_requests_total{service=\"edge-proxy\",status=\"200\",instance=\"i-2\"} 105 1700000300000
http_requests_total{service=\"edge-proxy\",status=\"500\",instance=\"i-2\"} 15 1700000300000
rpc_duration_bucket{service=\"edge-proxy\",instance=\"i-1\",le=\"0.1\"} 0 1700000000000
rpc_duration_bucket{service=\"edge-proxy\",instance=\"i-1\",le=\"0.5\"} 0 1700000000000
rpc_duration_bucket{service=\"edge-proxy\",instance=\"i-1\",le=\"1.0\"} 0 1700000000000
rpc_duration_bucket{service=\"edge-proxy\",instance=\"i-1\",le=\"+Inf\"} 0 1700000000000
rpc_duration_bucket{service=\"edge-proxy\",instance=\"i-1\",le=\"0.1\"} 80 1700000300000
rpc_duration_bucket{service=\"edge-proxy\",instance=\"i-1\",le=\"0.5\"} 95 1700000300000
rpc_duration_bucket{service=\"edge-proxy\",instance=\"i-1\",le=\"1.0\"} 100 1700000300000
rpc_duration_bucket{service=\"edge-proxy\",instance=\"i-1\",le=\"+Inf\"} 100 1700000300000
cpu_usage_pct{service=\"edge-proxy\",core=\"0\"} 40 1700000120000
cpu_usage_pct{service=\"edge-proxy\",core=\"0\"} 60 1700000240000
cpu_usage_pct{service=\"edge-proxy\",core=\"0\"} 80 1700000300000
";
    let ingest = send_http_request(
        addr,
        Method::POST,
        "/v1/prometheus/ingest?service=edge-proxy",
        &[("content-type", "text/plain")],
        prom_batch,
    )
    .await;
    assert_eq!(ingest.status, 200);

    // 2. Also ingest OTLP spans for `orders-svc` (NO explicit metrics!) to test synthesized RED series!
    let mut orders_spans = Vec::new();
    for idx in 0..10 {
        let is_err = idx >= 7; // 3/10 = 30% error rate
        orders_spans.push(json!({
            "trace_id": format!("ord-trace-{idx}"),
            "span_id": format!("ord-span-{idx}"),
            "service_name": "orders-svc",
            "operation_name": "POST /orders",
            "http_route": "/orders",
            "status_code": if is_err { 500 } else { 200 },
            "duration_ms": if is_err { 400.0 } else { 40.0 },
            "is_error": is_err,
            "recorded_at_utc": "2023-11-14T22:16:40Z" // 1700000200s (inside [1700000000, 1700000300])
        }));
    }
    let span_ingest = send_http_request(
        addr,
        Method::POST,
        "/v1/traces",
        &[("content-type", "application/json")],
        serde_json::to_vec(&orders_spans).unwrap(),
    )
    .await;
    assert_eq!(span_ingest.status, 200);

    // 3. Evaluate complex 5xx error ratio query across BOTH explicit (`edge-proxy`) AND synthesized (`orders-svc`)!
    // For edge-proxy: 5xx delta = (25-10) + (15-5) = 25; total delta = (170-100) + 15 + (105-50) + 10 = 150 -> 25/150 = 1/6 = 0.166666...
    // For orders-svc (synthesized from spans): 5xx = 3, total = 10 -> 0.30!
    let ratio_promql = r#"sum by (service) (rate(http_requests_total{status=~"5.."}[5m])) / sum by (service) (rate(http_requests_total[5m]))"#;
    let q_url = format!(
        "/api/v1/query?query={}&time=1700000300",
        percent_encode_query(ratio_promql)
    );
    let ratio_resp = send_http_request(addr, Method::GET, &q_url, &[], Bytes::new()).await;
    assert_eq!(ratio_resp.status, 200);
    let ratio_json: Value = serde_json::from_slice(&ratio_resp.body).unwrap();
    assert_eq!(ratio_json["status"], "success");
    assert_eq!(ratio_json["data"]["resultType"], "vector");
    let ratio_results = ratio_json["data"]["result"].as_array().unwrap();
    assert_eq!(ratio_results.len(), 2);

    let mut ratio_by_svc = BTreeMap::new();
    for item in ratio_results {
        let svc = item["metric"]["service"].as_str().unwrap().to_string();
        let val: f64 = item["value"][1].as_str().unwrap().parse().unwrap();
        ratio_by_svc.insert(svc, val);
    }
    assert!((ratio_by_svc["edge-proxy"] - (25.0 / 150.0)).abs() < 1e-6);
    assert!((ratio_by_svc["orders-svc"] - 0.30).abs() < 1e-6);

    // 4. Evaluate `histogram_quantile(0.95, sum by (le) (rate(rpc_duration_bucket[5m])))` via POST form-urlencoded
    // Bucket counts delta: <=0.1 is 80, <=0.5 is 95, <=1.0 is 100 -> rank 95 lands right at 0.5!
    let hist_promql = r#"histogram_quantile(0.95, sum by (le) (rate(rpc_duration_bucket[5m])))"#;
    let hist_post_body = format!(
        "query={}&time=1700000300",
        percent_encode_query(hist_promql)
    );
    let hist_resp = send_http_request(
        addr,
        Method::POST,
        "/api/v1/query",
        &[("content-type", "application/x-www-form-urlencoded")],
        hist_post_body,
    )
    .await;
    assert_eq!(hist_resp.status, 200);
    let hist_json: Value = serde_json::from_slice(&hist_resp.body).unwrap();
    let p95_val: f64 = hist_json["data"]["result"][0]["value"][1]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((p95_val - 0.5).abs() < 1e-6);

    // Also test synthesized span histogram quantile (`http_request_duration_ms_bucket`) + functions (`round`, `clamp_min`, `avg_over_time`)
    let fn_promql = r#"round(clamp_min(avg_over_time(cpu_usage_pct{core!="1"}[5m]), 50), 1)"#;
    let fn_resp = send_http_request(
        addr,
        Method::GET,
        &format!(
            "/api/v1/query?query={}&time=1700000300",
            percent_encode_query(fn_promql)
        ),
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(fn_resp.status, 200);
    let fn_json: Value = serde_json::from_slice(&fn_resp.body).unwrap();
    let avg_cpu: f64 = fn_json["data"]["result"][0]["value"][1]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((avg_cpu - 60.0).abs() < 1e-6);

    // 5. Evaluate `GET /api/v1/query_range` returning `resultType: "matrix"`
    let range_resp = send_http_request(
        addr,
        Method::GET,
        &format!(
            "/api/v1/query_range?query={}&start=1700000120&end=1700000300&step=60s",
            percent_encode_query("cpu_usage_pct{service=\"edge-proxy\"}")
        ),
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(range_resp.status, 200);
    let range_json: Value = serde_json::from_slice(&range_resp.body).unwrap();
    assert_eq!(range_json["status"], "success");
    assert_eq!(range_json["data"]["resultType"], "matrix");
    let matrix_values = range_json["data"]["result"][0]["values"]
        .as_array()
        .unwrap();
    assert_eq!(matrix_values.len(), 4); // 120, 180, 240, 300
    assert_eq!(matrix_values[0][1], "40");
    assert_eq!(matrix_values[2][1], "60");
    assert_eq!(matrix_values[3][1], "80");

    // 6. Verify `/api/v1/labels` and `/api/v1/label/{name}/values`
    let labels_resp =
        send_http_request(addr, Method::GET, "/api/v1/labels", &[], Bytes::new()).await;
    assert_eq!(labels_resp.status, 200);
    let labels_json: Value = serde_json::from_slice(&labels_resp.body).unwrap();
    let label_names: Vec<&str> = labels_json["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(label_names.contains(&"__name__"));
    assert!(label_names.contains(&"service"));
    assert!(label_names.contains(&"le"));
    assert!(label_names.contains(&"status"));

    let svc_vals_resp = send_http_request(
        addr,
        Method::GET,
        "/api/v1/label/service/values",
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(svc_vals_resp.status, 200);
    let svc_vals_json: Value = serde_json::from_slice(&svc_vals_resp.body).unwrap();
    let svc_vals: Vec<&str> = svc_vals_json["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(svc_vals.contains(&"edge-proxy"));
    assert!(svc_vals.contains(&"orders-svc"));

    // 7. Verify legacy `GET /api/v1/query?service=orders-svc` remains 100% intact!
    let legacy_resp = send_http_request(
        addr,
        Method::GET,
        "/api/v1/query?service=orders-svc",
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(legacy_resp.status, 200);
    let legacy_parsed: TelemetryQueryResponse = serde_json::from_slice(&legacy_resp.body).unwrap();
    assert_eq!(legacy_parsed.service, "orders-svc");
    assert_eq!(legacy_parsed.slo.total_spans, 10);
    assert_eq!(legacy_parsed.slo.error_spans, 3);

    handle.shutdown().await;
}

// ---------------------------------------------------------------------------
// 4. 9-Service AWS Emulator: Real AES-256-GCM KMS, Secrets, SSM, S3 Range,
//    EventBridge, IAM, and CoW Snapshot/Restore
// ---------------------------------------------------------------------------

#[tokio::test]
async fn aws_emulator_9_services_real_kms_crypto_and_cow_snapshot_restore() {
    let emulator = Arc::new(AwsEmulatorServer::new());
    let handle = emulator
        .clone()
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start AWS emulator");
    let addr = handle.local_addr();

    // 1. KMS (`TrentService.*`): CreateKey, Encrypt, Decrypt, GenerateDataKey with real AES-256-GCM
    let create_key_resp = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "TrentService.CreateKey"),
        ],
        serde_json::to_vec(&json!({
            "Description": "Forgeway production envelope CMK",
            "Alias": "alias/forgeway-app"
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(create_key_resp.status, 200);
    let key_meta =
        serde_json::from_slice::<Value>(&create_key_resp.body).unwrap()["KeyMetadata"].clone();
    let kms_key_id = key_meta["KeyId"].as_str().unwrap().to_string();
    let kms_key_arn = key_meta["Arn"].as_str().unwrap().to_string();

    let secret_plaintext = b"postgres://fw_admin:super-secret-prod-pw@db.internal:5432/app";
    let enc_ctx = json!({ "tenant": "acme-corp", "env": "prod" });

    let enc_1 = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "TrentService.Encrypt"),
        ],
        serde_json::to_vec(&json!({
            "KeyId": &kms_key_id,
            "Plaintext": BASE64_STD.encode(secret_plaintext),
            "EncryptionContext": enc_ctx,
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(enc_1.status, 200);
    let ct_b64_1 = serde_json::from_slice::<Value>(&enc_1.body).unwrap()["CiphertextBlob"]
        .as_str()
        .unwrap()
        .to_string();

    let enc_2 = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "TrentService.Encrypt"),
        ],
        serde_json::to_vec(&json!({
            "KeyId": "alias/forgeway-app",
            "Plaintext": BASE64_STD.encode(secret_plaintext),
            "EncryptionContext": enc_ctx,
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(enc_2.status, 200);
    let ct_b64_2 = serde_json::from_slice::<Value>(&enc_2.body).unwrap()["CiphertextBlob"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(
        ct_b64_1, ct_b64_2,
        "distinct random 96-bit nonces must produce distinct ciphertexts"
    );

    // Wrong EncryptionContext must fail AEAD authentication!
    let bad_aad_dec = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "TrentService.Decrypt"),
        ],
        serde_json::to_vec(&json!({
            "CiphertextBlob": &ct_b64_1,
            "EncryptionContext": { "tenant": "attacker", "env": "prod" },
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(bad_aad_dec.status, 400);

    // Tampered ciphertext byte must fail AEAD tag check!
    let mut tampered_raw = BASE64_STD.decode(&ct_b64_1).unwrap();
    let last_idx = tampered_raw.len() - 1;
    tampered_raw[last_idx] ^= 0x55;
    let bad_tag_dec = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "TrentService.Decrypt"),
        ],
        serde_json::to_vec(&json!({
            "CiphertextBlob": BASE64_STD.encode(tampered_raw),
            "EncryptionContext": enc_ctx,
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(bad_tag_dec.status, 400);

    // Valid Decrypt recovers exact plaintext
    let good_dec = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "TrentService.Decrypt"),
        ],
        serde_json::to_vec(&json!({
            "CiphertextBlob": &ct_b64_1,
            "EncryptionContext": enc_ctx,
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(good_dec.status, 200);
    let dec_json: Value = serde_json::from_slice(&good_dec.body).unwrap();
    assert_eq!(dec_json["KeyId"], kms_key_arn);
    assert_eq!(
        BASE64_STD
            .decode(dec_json["Plaintext"].as_str().unwrap())
            .unwrap(),
        secret_plaintext
    );

    // GenerateDataKey (`AES_256` -> 32-byte key + decryptable CiphertextBlob)
    let gdk_resp = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "TrentService.GenerateDataKey"),
        ],
        serde_json::to_vec(&json!({
            "KeyId": &kms_key_id,
            "KeySpec": "AES_256",
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(gdk_resp.status, 200);
    let gdk_json: Value = serde_json::from_slice(&gdk_resp.body).unwrap();
    let gdk_pt = BASE64_STD
        .decode(gdk_json["Plaintext"].as_str().unwrap())
        .unwrap();
    assert_eq!(gdk_pt.len(), 32);
    let gdk_ct_b64 = gdk_json["CiphertextBlob"].as_str().unwrap().to_string();

    let gdk_dec = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "TrentService.Decrypt"),
        ],
        serde_json::to_vec(&json!({ "CiphertextBlob": &gdk_ct_b64 })).unwrap(),
    )
    .await;
    assert_eq!(gdk_dec.status, 200);
    let gdk_dec_pt = BASE64_STD
        .decode(
            serde_json::from_slice::<Value>(&gdk_dec.body).unwrap()["Plaintext"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
    assert_eq!(gdk_dec_pt, gdk_pt);

    // 2. Secrets Manager (`CreateSecret`, `PutSecretValue`, `GetSecretValue`, `ListSecrets`)
    let sm_create = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "secretsmanager.CreateSecret"),
        ],
        serde_json::to_vec(&json!({
            "Name": "prod/stripe/api-key",
            "SecretString": "sk_live_initial_v1",
            "KmsKeyId": &kms_key_id,
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(sm_create.status, 200);

    let sm_put = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "secretsmanager.PutSecretValue"),
        ],
        serde_json::to_vec(&json!({
            "SecretId": "prod/stripe/api-key",
            "SecretString": "sk_live_rotated_v2",
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(sm_put.status, 200);

    let sm_get = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "secretsmanager.GetSecretValue"),
        ],
        serde_json::to_vec(&json!({ "SecretId": "prod/stripe/api-key" })).unwrap(),
    )
    .await;
    assert_eq!(sm_get.status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&sm_get.body).unwrap()["SecretString"],
        "sk_live_rotated_v2"
    );

    let sm_list = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "secretsmanager.ListSecrets"),
        ],
        b"{}".as_slice(),
    )
    .await;
    assert_eq!(sm_list.status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&sm_list.body).unwrap()["SecretList"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 3. SSM Parameter Store (`PutParameter`, `GetParameter`, `GetParametersByPath` with KMS `SecureString`)
    for (param_name, param_type, param_val) in [
        (
            "/prod/checkout/webhook_secret",
            "SecureString",
            "whsec_kms_encrypted_99",
        ),
        ("/prod/checkout/max_retries", "String", "5"),
    ] {
        let put_p = send_http_request(
            addr,
            Method::POST,
            "/",
            &[
                ("content-type", "application/x-amz-json-1.1"),
                ("x-amz-target", "AmazonSSM.PutParameter"),
            ],
            serde_json::to_vec(&json!({
                "Name": param_name,
                "Type": param_type,
                "Value": param_val,
                "Overwrite": true,
            }))
            .unwrap(),
        )
        .await;
        assert_eq!(put_p.status, 200);
    }

    // Without decryption, SecureString returns KMS ciphertext (NOT plaintext!)
    let ssm_encrypted = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "AmazonSSM.GetParameter"),
        ],
        serde_json::to_vec(&json!({
            "Name": "/prod/checkout/webhook_secret",
            "WithDecryption": false,
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(ssm_encrypted.status, 200);
    let raw_ct_val = serde_json::from_slice::<Value>(&ssm_encrypted.body).unwrap()["Parameter"]
        ["Value"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(raw_ct_val, "whsec_kms_encrypted_99");
    assert!(BASE64_STD
        .decode(&raw_ct_val)
        .unwrap()
        .starts_with(b"MFKMS1"));

    // WithDecryption=true decrypts via the emulator's real AES-256-GCM KMS key!
    let ssm_by_path = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "AmazonSSM.GetParametersByPath"),
        ],
        serde_json::to_vec(&json!({
            "Path": "/prod",
            "Recursive": true,
            "WithDecryption": true,
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(ssm_by_path.status, 200);
    let path_params = serde_json::from_slice::<Value>(&ssm_by_path.body).unwrap()["Parameters"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(path_params.len(), 2);
    let wh_param = path_params
        .iter()
        .find(|p| p["Name"] == "/prod/checkout/webhook_secret")
        .unwrap();
    assert_eq!(wh_param["Value"], "whsec_kms_encrypted_99");

    // 4. S3 Range (`206 Partial Content`) & `ListObjectsV2` (`delimiter` + `continuation-token`)
    let _ = send_http_request(addr, Method::PUT, "/artifacts-prod", &[], Bytes::new()).await;
    let _ = send_http_request(
        addr,
        Method::PUT,
        "/artifacts-prod/releases/v1/bundle.tar",
        &[],
        "0123456789ABCDEF-forgeway-archive",
    )
    .await;
    let _ = send_http_request(
        addr,
        Method::PUT,
        "/artifacts-prod/releases/v2/bundle.tar",
        &[],
        "v2-payload",
    )
    .await;

    let range_get = send_http_request(
        addr,
        Method::GET,
        "/artifacts-prod/releases/v1/bundle.tar",
        &[("range", "bytes=10-15")],
        Bytes::new(),
    )
    .await;
    assert_eq!(range_get.status, 206);
    assert_eq!(range_get.body.as_ref(), b"ABCDEF");
    assert_eq!(
        range_get.headers.get("content-range").map(String::as_str),
        Some("bytes 10-15/33")
    );

    let list_v2 = send_http_request(
        addr,
        Method::GET,
        "/artifacts-prod?list-type=2&prefix=releases/&delimiter=/",
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(list_v2.status, 200);
    let list_v2_xml = std::str::from_utf8(&list_v2.body).unwrap();
    assert!(list_v2_xml.contains("<CommonPrefixes><Prefix>releases/v1/</Prefix></CommonPrefixes>"));
    assert!(list_v2_xml.contains("<CommonPrefixes><Prefix>releases/v2/</Prefix></CommonPrefixes>"));

    // 5. IAM (`CreateRole`, `GetRole`, `ListRoles`) & EventBridge (`PutEvents`, `ListEvents`)
    let iam_create = send_http_request(
        addr,
        Method::POST,
        "/",
        &[("content-type", "application/x-www-form-urlencoded")],
        "Action=CreateRole&RoleName=forgeway-canary-role&AssumeRolePolicyDocument=%7B%22Version%22%3A%222012-10-17%22%7D",
    )
    .await;
    assert_eq!(iam_create.status, 200);
    assert!(std::str::from_utf8(&iam_create.body)
        .unwrap()
        .contains("arn:aws:iam::000000000000:role/forgeway-canary-role"));

    let iam_get = send_http_request(
        addr,
        Method::POST,
        "/",
        &[("content-type", "application/x-www-form-urlencoded")],
        "Action=GetRole&RoleName=forgeway-canary-role",
    )
    .await;
    assert_eq!(iam_get.status, 200);

    let iam_list = send_http_request(
        addr,
        Method::POST,
        "/",
        &[("content-type", "application/x-www-form-urlencoded")],
        "Action=ListRoles",
    )
    .await;
    assert_eq!(iam_list.status, 200);
    assert!(std::str::from_utf8(&iam_list.body)
        .unwrap()
        .contains("<RoleName>forgeway-canary-role</RoleName>"));

    let eb_put = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "AWSEvents.PutEvents"),
        ],
        serde_json::to_vec(&json!({
            "Entries": [{
                "Source": "forgeway.rollout",
                "DetailType": "CanaryPromoted",
                "Detail": "{\"service\":\"checkout\",\"version\":\"v42\"}",
                "EventBusName": "default"
            }]
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(eb_put.status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&eb_put.body).unwrap()["FailedEntryCount"],
        0
    );

    let eb_list = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "AWSEvents.ListEvents"),
        ],
        serde_json::to_vec(&json!({ "Source": "forgeway.rollout" })).unwrap(),
    )
    .await;
    assert_eq!(eb_list.status, 200);
    let eb_events = serde_json::from_slice::<Value>(&eb_list.body).unwrap()["Events"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(eb_events.len(), 1);
    assert_eq!(eb_events[0]["DetailType"], "CanaryPromoted");

    // 6. CoW Snapshot (`save_to_dir` -> `open_from_dir`): verify KMS ciphertexts, Secrets Manager,
    //    SSM `SecureString`, IAM, and EventBridge survive snapshot/restore!
    let snap_dir = tempdir().expect("snap dir");
    emulator
        .save_to_dir(snap_dir.path())
        .expect("save_to_dir 9-service state");

    let restored = Arc::new(
        AwsEmulatorServer::open_from_dir(snap_dir.path()).expect("open_from_dir snapshot"),
    );
    let restored_handle = restored
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start restored emulator");
    let r_addr = restored_handle.local_addr();

    // Decrypt pre-snapshot KMS ciphertext in the restored emulator!
    let restored_kms_dec = send_http_request(
        r_addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "TrentService.Decrypt"),
        ],
        serde_json::to_vec(&json!({
            "CiphertextBlob": &ct_b64_1,
            "EncryptionContext": enc_ctx,
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(restored_kms_dec.status, 200);
    assert_eq!(
        BASE64_STD
            .decode(
                serde_json::from_slice::<Value>(&restored_kms_dec.body).unwrap()["Plaintext"]
                    .as_str()
                    .unwrap()
            )
            .unwrap(),
        secret_plaintext
    );

    // Decrypt pre-snapshot SSM SecureString & Secrets Manager secret in restored emulator!
    let restored_ssm = send_http_request(
        r_addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "AmazonSSM.GetParameter"),
        ],
        serde_json::to_vec(&json!({
            "Name": "/prod/checkout/webhook_secret",
            "WithDecryption": true,
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(restored_ssm.status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&restored_ssm.body).unwrap()["Parameter"]["Value"],
        "whsec_kms_encrypted_99"
    );

    let restored_sm = send_http_request(
        r_addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "secretsmanager.GetSecretValue"),
        ],
        serde_json::to_vec(&json!({ "SecretId": "prod/stripe/api-key" })).unwrap(),
    )
    .await;
    assert_eq!(restored_sm.status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&restored_sm.body).unwrap()["SecretString"],
        "sk_live_rotated_v2"
    );

    restored_handle.shutdown().await;
    handle.shutdown().await;
}

#[tokio::test]
async fn promql_synthesized_histograms_post_range_and_s3_v2_pagination_dynamodb_snapshot() {
    let store = Arc::new(TelemetryStore::open_in_memory().unwrap());
    let gateway = Arc::new(TelemetryGatewayServer::new(Arc::clone(&store)));
    let gw_handle = gateway
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let gw_addr = gw_handle.local_addr();

    // Ingest 20 spans for `search-svc` (18 fast 20ms spans + 2 slow 800ms spans)
    let mut spans = Vec::new();
    for i in 0..20 {
        let slow = i >= 18;
        spans.push(json!({
            "trace_id": format!("srch-t-{i}"),
            "span_id": format!("srch-s-{i}"),
            "service_name": "search-svc",
            "operation_name": "GET /search",
            "http_route": "/search",
            "status_code": 200,
            "duration_ms": if slow { 800.0 } else { 20.0 },
            "is_error": false,
            "recorded_at_utc": "2023-11-14T22:15:00Z" // 1700000100s
        }));
    }
    let ingest = send_http_request(
        gw_addr,
        Method::POST,
        "/v1/traces",
        &[("content-type", "application/json")],
        serde_json::to_vec(&spans).unwrap(),
    )
    .await;
    assert_eq!(ingest.status, 200);

    // Evaluate `histogram_quantile` over synthesized `http_request_duration_ms_bucket` and `http_request_duration_seconds_bucket`
    let p95_ms_q = r#"histogram_quantile(0.95, sum by (le) (rate(http_request_duration_ms_bucket{service="search-svc"}[5m])))"#;
    let p95_resp = send_http_request(
        gw_addr,
        Method::GET,
        &format!(
            "/api/v1/query?query={}&time=1700000200",
            percent_encode_query(p95_ms_q)
        ),
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(p95_resp.status, 200);
    let p95_json: Value = serde_json::from_slice(&p95_resp.body).unwrap();
    let p95_ms: f64 = p95_json["data"]["result"][0]["value"][1]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        (500.0..=1_000.0).contains(&p95_ms),
        "expected synthesized p95_ms in (500..=1000], got {p95_ms}"
    );

    // Evaluate `POST /api/v1/query_range` with `avg by (service)` and `scalar - vector`
    let post_range_body = format!(
        "query={}&start=1700000100&end=1700000220&step=60",
        percent_encode_query(
            r#"100 - avg by (service) (http_requests_total{service="search-svc"}) + count by (service) (http_requests_total{service="search-svc"})"#
        )
    );
    let post_range_resp = send_http_request(
        gw_addr,
        Method::POST,
        "/api/v1/query_range",
        &[("content-type", "application/x-www-form-urlencoded")],
        post_range_body,
    )
    .await;
    assert_eq!(post_range_resp.status, 200);
    let pr_json: Value = serde_json::from_slice(&post_range_resp.body).unwrap();
    assert_eq!(pr_json["data"]["resultType"], "matrix");
    // 100 - 20 + 1 = 81 across all 3 steps (100, 160, 220)
    assert_eq!(
        pr_json["data"]["result"][0]["values"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(pr_json["data"]["result"][0]["values"][0][1], "81");

    gw_handle.shutdown().await;

    // Also test S3 ListObjectsV2 pagination (`max-keys` + `continuation-token`), `416` invalid Range,
    // and DynamoDB persistence across `save_to_dir` / `open_from_dir`!
    let emu = Arc::new(AwsEmulatorServer::new());
    let emu_handle = emu
        .clone()
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let emu_addr = emu_handle.local_addr();

    let _ = send_http_request(emu_addr, Method::PUT, "/paged-bucket", &[], Bytes::new()).await;
    for k in ["a.txt", "b.txt", "c.txt"] {
        let _ = send_http_request(
            emu_addr,
            Method::PUT,
            &format!("/paged-bucket/{k}"),
            &[],
            "01234",
        )
        .await;
    }

    let bad_range = send_http_request(
        emu_addr,
        Method::GET,
        "/paged-bucket/a.txt",
        &[("range", "bytes=99-120")],
        Bytes::new(),
    )
    .await;
    assert_eq!(bad_range.status, 416);

    let page1 = send_http_request(
        emu_addr,
        Method::GET,
        "/paged-bucket?list-type=2&max-keys=2",
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(page1.status, 200);
    let page1_xml = std::str::from_utf8(&page1.body).unwrap();
    assert!(page1_xml.contains("<IsTruncated>true</IsTruncated>"));
    let tok_start =
        page1_xml.find("<NextContinuationToken>").unwrap() + "<NextContinuationToken>".len();
    let tok_end = page1_xml.find("</NextContinuationToken>").unwrap();
    let next_tok = &page1_xml[tok_start..tok_end];

    let page2 = send_http_request(
        emu_addr,
        Method::GET,
        &format!(
            "/paged-bucket?list-type=2&max-keys=2&continuation-token={}",
            percent_encode_query(next_tok)
        ),
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(page2.status, 200);
    let page2_xml = std::str::from_utf8(&page2.body).unwrap();
    assert!(page2_xml.contains("<IsTruncated>false</IsTruncated>"));
    assert!(page2_xml.contains("<Key>c.txt</Key>"));

    // Create DynamoDB table + PutItem, snapshot, restore, and Scan in restored emulator!
    let _ = send_http_request(
        emu_addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", "DynamoDB_20120810.CreateTable"),
        ],
        serde_json::to_vec(&json!({
            "TableName": "ForkState",
            "KeySchema": [{ "AttributeName": "id", "KeyType": "HASH" }],
        }))
        .unwrap(),
    )
    .await;
    let _ = send_http_request(
        emu_addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", "DynamoDB_20120810.PutItem"),
        ],
        serde_json::to_vec(&json!({
            "TableName": "ForkState",
            "Item": { "id": { "S": "fork-1" }, "ready": { "BOOL": true } }
        }))
        .unwrap(),
    )
    .await;

    let snap = tempdir().unwrap();
    emu.save_to_dir(snap.path()).unwrap();

    let restored = Arc::new(AwsEmulatorServer::open_from_dir(snap.path()).unwrap());
    let r_handle = restored
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let ddb_scan = send_http_request(
        r_handle.local_addr(),
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", "DynamoDB_20120810.Scan"),
        ],
        serde_json::to_vec(&json!({ "TableName": "ForkState" })).unwrap(),
    )
    .await;
    assert_eq!(ddb_scan.status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&ddb_scan.body).unwrap()["Count"],
        1
    );

    r_handle.shutdown().await;
    emu_handle.shutdown().await;
}
