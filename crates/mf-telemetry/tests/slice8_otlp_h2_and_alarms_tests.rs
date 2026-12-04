//! Slice 8 integration tests: HTTP/2 (h2c prior-knowledge) OTLP gRPC ingestion alongside HTTP/1.1
//! on the same `TelemetryGatewayServer` port, zero-config Perses + SLO observability generation,
//! `AlarmEngine` lifecycle (`Firing` -> `Acknowledged` -> `Resolved`), and PromQL evaluation.

use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use http::{header, Method, Request, StatusCode, Version};
use http_body_util::{BodyExt, Full};
use hyper_util::rt::{TokioExecutor, TokioIo};
use mf_protocol::{MakefastConfig, ServiceSpec};
use mf_telemetry::{
    encode_grpc_frame, generate_service_observability, write_observability_bundle, AlarmEngine,
    AlarmState, AlarmStore, OncallSchedule, TelemetryGatewayServer, TelemetryStore,
    GRPC_TRACE_EXPORT_PATH,
};
use opentelemetry_proto::tonic::collector::trace::v1::{
    ExportTraceServiceRequest, ExportTraceServiceResponse,
};
use opentelemetry_proto::tonic::common::v1::{any_value, AnyValue, KeyValue};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{
    status, ResourceSpans, ScopeSpans, Span as ProtoSpan, Status as ProtoStatus,
};
use prost::Message;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpStream;

fn kv_str(k: &str, v: &str) -> KeyValue {
    KeyValue {
        key: k.to_string(),
        value: Some(AnyValue {
            value: Some(any_value::Value::StringValue(v.to_string())),
        }),
        ..Default::default()
    }
}

fn kv_int(k: &str, v: i64) -> KeyValue {
    KeyValue {
        key: k.to_string(),
        value: Some(AnyValue {
            value: Some(any_value::Value::IntValue(v)),
        }),
        ..Default::default()
    }
}

async fn send_h2c_request(
    addr: SocketAddr,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> (StatusCode, Version, http::HeaderMap, Bytes) {
    let stream = TcpStream::connect(addr).await.expect("connect h2c");
    let _ = stream.set_nodelay(true);
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http2::handshake(TokioExecutor::new(), io)
        .await
        .expect("http2 prior-knowledge handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let uri = format!("http://{addr}{path}");
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .version(Version::HTTP_2);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let req = builder
        .body(Full::new(Bytes::from(body)))
        .expect("build h2 request");

    let resp = sender.send_request(req).await.expect("send h2 request");
    let status = resp.status();
    let version = resp.version();
    let resp_headers = resp.headers().clone();
    let resp_body = resp
        .into_body()
        .collect()
        .await
        .expect("read h2 response body")
        .to_bytes();
    (status, version, resp_headers, resp_body)
}

async fn send_http1_request(
    addr: SocketAddr,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> (StatusCode, Version, http::HeaderMap, Bytes) {
    let stream = TcpStream::connect(addr).await.expect("connect http1");
    let _ = stream.set_nodelay(true);
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("http1 handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, addr.to_string());
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let req = builder
        .body(Full::new(Bytes::from(body)))
        .expect("build http1 request");

    let resp = sender.send_request(req).await.expect("send http1 request");
    let status = resp.status();
    let version = resp.version();
    let resp_headers = resp.headers().clone();
    let resp_body = resp
        .into_body()
        .collect()
        .await
        .expect("read http1 response body")
        .to_bytes();
    (status, version, resp_headers, resp_body)
}

fn build_otlp_trace_request(service: &str, spans: Vec<ProtoSpan>) -> ExportTraceServiceRequest {
    ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: Some(Resource {
                attributes: vec![kv_str("service.name", service)],
                dropped_attributes_count: 0,
                entity_refs: vec![],
            }),
            scope_spans: vec![ScopeSpans {
                scope: None,
                spans,
                schema_url: String::new(),
            }],
            schema_url: String::new(),
        }],
    }
}

#[tokio::test]
async fn http2_h2c_otlp_grpc_and_http1_share_single_gateway_port() {
    let store = Arc::new(TelemetryStore::open_in_memory().expect("open telemetry store"));
    let gateway = Arc::new(TelemetryGatewayServer::new(Arc::clone(&store)));
    let handle = gateway
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start gateway");
    let addr = handle.local_addr();

    // 1. Real HTTP/2 (h2c prior-knowledge) OTLP gRPC TraceService/Export with 5-byte gRPC frame
    let trace_req = build_otlp_trace_request(
        "checkout-h2",
        vec![
            ProtoSpan {
                trace_id: vec![0xAA; 16],
                span_id: vec![0x01; 8],
                name: "POST /v1/checkout".to_string(),
                start_time_unix_nano: 1_700_000_100_000_000_000,
                end_time_unix_nano: 1_700_000_100_045_000_000,
                attributes: vec![
                    kv_str("http.route", "/v1/checkout"),
                    kv_int("http.response.status_code", 200),
                ],
                status: Some(ProtoStatus {
                    message: String::new(),
                    code: status::StatusCode::Ok as i32,
                }),
                ..Default::default()
            },
            ProtoSpan {
                trace_id: vec![0xBB; 16],
                span_id: vec![0x02; 8],
                name: "POST /v1/checkout".to_string(),
                start_time_unix_nano: 1_700_000_101_000_000_000,
                end_time_unix_nano: 1_700_000_101_320_000_000,
                attributes: vec![
                    kv_str("http.route", "/v1/checkout"),
                    kv_int("http.response.status_code", 503),
                ],
                status: Some(ProtoStatus {
                    message: "upstream timeout".to_string(),
                    code: status::StatusCode::Error as i32,
                }),
                ..Default::default()
            },
        ],
    );

    let framed_body =
        encode_grpc_frame(&trace_req.encode_to_vec()).expect("encode 5-byte gRPC frame");
    let (h2_status, h2_ver, h2_headers, h2_body) = send_h2c_request(
        addr,
        Method::POST,
        GRPC_TRACE_EXPORT_PATH,
        &[("content-type", "application/grpc+proto")],
        framed_body,
    )
    .await;

    assert_eq!(h2_status, StatusCode::OK);
    assert_eq!(h2_ver, Version::HTTP_2);
    assert_eq!(
        h2_headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/grpc+proto")
    );
    assert_eq!(
        h2_headers.get("grpc-status").and_then(|v| v.to_str().ok()),
        Some("0")
    );
    assert!(h2_body.len() >= 5, "expected 5-byte gRPC response frame");
    assert_eq!(h2_body[0], 0);
    let resp_len = u32::from_be_bytes([h2_body[1], h2_body[2], h2_body[3], h2_body[4]]) as usize;
    assert_eq!(h2_body.len(), 5 + resp_len);
    let decoded_resp = ExportTraceServiceResponse::decode(&h2_body[5..])
        .expect("decode ExportTraceServiceResponse");
    assert!(decoded_resp.partial_success.is_none());

    // Confirm spans stored in TelemetryStore
    let stored = store.list_spans("checkout-h2", 10).expect("list spans");
    assert_eq!(stored.len(), 2);
    assert!(stored
        .iter()
        .any(|s| s.status_code == 503 && s.is_error && (s.duration_ms - 320.0).abs() < 1e-6));
    assert!(stored
        .iter()
        .any(|s| s.status_code == 200 && !s.is_error && (s.duration_ms - 45.0).abs() < 1e-6));

    // 2. Verify HTTP/1.1 OTLP JSON ingestion continues working cleanly on the exact same port
    let http1_payload = serde_json::to_vec(&json!({
        "resourceSpans": [{
            "resource": {
                "attributes": [{ "key": "service.name", "value": { "stringValue": "checkout-h2" } }]
            },
            "scopeSpans": [{
                "spans": [{
                    "traceId": "cccccccccccccccccccccccccccccccc",
                    "spanId": "0303030303030303",
                    "name": "GET /healthz",
                    "startTimeUnixNano": "1700000102000000000",
                    "endTimeUnixNano": "1700000102005000000",
                    "attributes": [
                        { "key": "http.route", "value": { "stringValue": "/healthz" } },
                        { "key": "http.response.status_code", "value": { "intValue": 200 } }
                    ]
                }]
            }]
        }]
    }))
    .unwrap();
    let (h1_status, h1_ver, _, h1_body) = send_http1_request(
        addr,
        Method::POST,
        "/v1/traces",
        &[("content-type", "application/json")],
        http1_payload,
    )
    .await;
    assert_eq!(h1_status, StatusCode::OK);
    assert_eq!(h1_ver, Version::HTTP_11);
    let h1_json: Value = serde_json::from_slice(&h1_body).unwrap();
    assert_eq!(h1_json["ingested_spans"], 1);
    assert_eq!(store.list_spans("checkout-h2", 10).unwrap().len(), 3);

    handle.shutdown().await;
}

#[tokio::test]
async fn zero_config_observability_bundle_alarms_lifecycle_and_promql_queries() {
    // 1. Zero-config Perses dashboards + SLO alert rules generation
    let mut config = MakefastConfig::named("payments-platform");
    config.services = vec![ServiceSpec {
        name: "ledger-api".to_string(),
        command: "cargo run --bin ledger-api".to_string(),
        port: 8080,
        health_path: "/healthz".to_string(),
        env: Default::default(),
    }];

    let bundle =
        generate_service_observability(&config, &["checkout-api".to_string()], 0.99, 150.0);
    assert_eq!(bundle.services, vec!["checkout-api", "ledger-api"]);
    assert_eq!(bundle.dashboards.len(), 2);
    assert_eq!(bundle.alert_rules.len(), 2);
    for dash in &bundle.dashboards {
        assert_eq!(dash.kind, "Dashboard");
        assert!(dash.spec.panels.contains_key("request_rate"));
        assert!(dash.spec.panels.contains_key("error_rate_pct"));
        assert!(dash.spec.panels.contains_key("latency_percentiles"));
        assert!(dash.spec.panels.contains_key("active_alarms"));
    }

    let out_dir = TempDir::new().expect("temp bundle dir");
    let written = write_observability_bundle(&bundle, out_dir.path(), false)
        .expect("write observability bundle");
    assert_eq!(written.len(), 4);

    // 2. Attach AlarmEngine with generated SLO alert rules + on-call schedule to TelemetryGatewayServer
    let telemetry_store = Arc::new(TelemetryStore::open_in_memory().expect("telemetry store"));
    let alarm_store = Arc::new(AlarmStore::open_in_memory().expect("alarm store"));
    let alarm_engine = Arc::new(AlarmEngine::with_rules(
        Arc::clone(&alarm_store),
        bundle.alert_rules.clone(),
    ));
    alarm_engine
        .upsert_schedule(&OncallSchedule {
            schedule_id: "sched-checkout".to_string(),
            service: "checkout-api".to_string(),
            primary_actor: "oncall-alice".to_string(),
            secondary_actor: "oncall-bob".to_string(),
            escalate_after_secs: 300,
        })
        .expect("upsert oncall schedule");

    let gateway = Arc::new(TelemetryGatewayServer::with_alarm_engine(
        Arc::clone(&telemetry_store),
        Arc::clone(&alarm_engine),
    ));
    let handle = gateway
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start gateway");
    let addr = handle.local_addr();

    // 3. Ingest 6 failing + high-latency spans for `checkout-api` over HTTP/2 gRPC -> triggers AlarmEngine!
    let mut breach_spans = Vec::new();
    for i in 0u8..6 {
        let is_err = i < 3; // 50% error rate > 1% budget, plus 250ms > 150ms p99 budget
        breach_spans.push(ProtoSpan {
            trace_id: vec![0x10 + i; 16],
            span_id: vec![0x20 + i; 8],
            name: "POST /v1/charge".to_string(),
            start_time_unix_nano: 1_700_000_200_000_000_000 + u64::from(i) * 1_000_000_000,
            end_time_unix_nano: 1_700_000_200_250_000_000 + u64::from(i) * 1_000_000_000,
            attributes: vec![
                kv_str("http.route", "/v1/charge"),
                kv_int("http.response.status_code", if is_err { 500 } else { 200 }),
            ],
            status: Some(ProtoStatus {
                message: if is_err {
                    "charge failed".to_string()
                } else {
                    String::new()
                },
                code: if is_err {
                    status::StatusCode::Error as i32
                } else {
                    status::StatusCode::Ok as i32
                },
            }),
            ..Default::default()
        });
    }
    let trace_req = build_otlp_trace_request("checkout-api", breach_spans);
    let framed = encode_grpc_frame(&trace_req.encode_to_vec()).unwrap();
    let (grpc_status, grpc_ver, _, _) = send_h2c_request(
        addr,
        Method::POST,
        GRPC_TRACE_EXPORT_PATH,
        &[("content-type", "application/grpc+proto")],
        framed,
    )
    .await;
    assert_eq!(grpc_status, StatusCode::OK);
    assert_eq!(grpc_ver, Version::HTTP_2);

    // 4. Verify AlarmEngine lifecycle: Firing -> Acknowledged -> Resolved
    let firing = alarm_store
        .list_alarms(Some(AlarmState::Firing))
        .expect("list firing alarms");
    assert_eq!(firing.len(), 1);
    let alarm = &firing[0];
    assert_eq!(alarm.service, "checkout-api");
    assert_eq!(alarm.state, AlarmState::Firing);
    assert_eq!(alarm.assigned_oncall.as_deref(), Some("oncall-alice"));
    assert_eq!(alarm.failing_route.as_deref(), Some("/v1/charge"));
    assert!(alarm.error_rate >= 0.49);

    let acked = alarm_engine
        .acknowledge_alarm(&alarm.alarm_id, "oncall-alice")
        .expect("acknowledge alarm");
    assert_eq!(acked.state, AlarmState::Acknowledged);
    assert_eq!(acked.acknowledged_by.as_deref(), Some("oncall-alice"));
    assert!(acked.acknowledged_at_utc.is_some());

    let resolved = alarm_engine
        .resolve_alarm(&alarm.alarm_id)
        .expect("resolve alarm");
    assert_eq!(resolved.state, AlarmState::Resolved);
    assert!(alarm_store.list_active_alarms().unwrap().is_empty());

    // 5. Ingest Prometheus metrics and query them via PromQL `/api/v1/query`
    let prom_body = "\
# TYPE http_requests_total counter
http_requests_total{route=\"/v1/charge\",status=\"200\"} 42
http_requests_total{route=\"/v1/charge\",status=\"500\"} 8
";
    let (ingest_status, _, _, _) = send_http1_request(
        addr,
        Method::POST,
        "/v1/prometheus/ingest?service=checkout-api",
        &[("content-type", "text/plain")],
        prom_body.as_bytes().to_vec(),
    )
    .await;
    assert_eq!(ingest_status, StatusCode::OK);

    // PromQL instant query over HTTP/2 AND HTTP/1.1
    let (prom_status, prom_ver, _, prom_resp_body) = send_h2c_request(
        addr,
        Method::POST,
        "/api/v1/query",
        &[("content-type", "application/x-www-form-urlencoded")],
        b"query=sum(http_requests_total%7Bservice%3D%22checkout-api%22%7D)".to_vec(),
    )
    .await;
    assert_eq!(prom_status, StatusCode::OK);
    assert_eq!(prom_ver, Version::HTTP_2);
    let prom_json: Value = serde_json::from_slice(&prom_resp_body).unwrap();
    assert_eq!(prom_json["status"], "success");
    assert_eq!(prom_json["data"]["resultType"], "vector");
    let result_arr = prom_json["data"]["result"]
        .as_array()
        .expect("result array");
    assert_eq!(result_arr.len(), 1);
    let total_val: f64 = result_arr[0]["value"][1]
        .as_str()
        .expect("promql numeric string")
        .parse()
        .expect("parse float");
    assert!((total_val - 50.0).abs() < 1e-6);

    // Also verify SLO summary query `/api/v1/query?service=checkout-api`
    let (slo_status, _, _, slo_body) = send_http1_request(
        addr,
        Method::GET,
        "/api/v1/query?service=checkout-api",
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(slo_status, StatusCode::OK);
    let slo_json: Value = serde_json::from_slice(&slo_body).unwrap();
    assert_eq!(slo_json["service"], "checkout-api");
    assert_eq!(slo_json["ok"], false);
    assert_eq!(slo_json["slo"]["total_spans"], 6);

    handle.shutdown().await;
}
