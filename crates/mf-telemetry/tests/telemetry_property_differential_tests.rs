//! Property-based and differential tests for `mf-telemetry`:
//! - Telemetry SLO summary latency quantile ordering (`0.0 <= p50 <= p95 <= p99`) & exact `error_rate`
//! - `AlarmEngine` state-machine invariants (`Firing` -> `Acknowledged` -> `Resolved`)
//! - PromQL instant evaluator algebraic invariants (`sum`, `count`, `avg`, `rate`) vs direct arithmetic oracle
//! - OTLP HTTP/1.1 JSON vs. HTTP/1.1 Protobuf vs. HTTP/2 (`h2c`) gRPC differential gateway ingestion
//! - `AwsEmulatorServer` live S3/DynamoDB/SQS state vs. `save_to_dir` -> `open_from_dir` differential equality

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use http::{header, Method, Request, StatusCode, Version};
use http_body_util::{BodyExt, Full};
use hyper_util::rt::{TokioExecutor, TokioIo};
use mf_protocol::RiskLevel;
use mf_telemetry::{
    encode_grpc_frame, evaluate_promql_instant, format_cli_alarm_banner, AlarmEngine, AlarmState,
    AlarmStore, AwsEmulatorServer, MetricPoint, OncallSchedule, PromEvalResult, SloAlertRule,
    SpanRecord, TelemetryGatewayServer, TelemetryStore, GRPC_TRACE_EXPORT_PATH,
};
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{any_value, AnyValue, KeyValue};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{
    status, ResourceSpans, ScopeSpans, Span as ProtoSpan, Status as ProtoStatus,
};
use proptest::prelude::*;
use prost::Message;
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::net::TcpStream;

#[derive(Debug, Clone)]
struct SynthSpanSpec {
    duration_ms: f64,
    status_code: u16,
    is_error: bool,
    route: &'static str,
}

fn arb_span_spec() -> impl Strategy<Value = SynthSpanSpec> {
    (
        0.0f64..=10_000.0f64,
        prop_oneof![
            Just(200u16),
            Just(201u16),
            Just(400u16),
            Just(404u16),
            Just(500u16),
            Just(503u16)
        ],
        any::<bool>(),
        prop_oneof![Just("/v1/pay"), Just("/v1/orders"), Just("/v1/health")],
    )
        .prop_map(
            |(duration_ms, status_code, is_error, route)| SynthSpanSpec {
                duration_ms,
                status_code,
                is_error,
                route,
            },
        )
}

fn extract_single_vector_value(res: PromEvalResult) -> f64 {
    match res {
        PromEvalResult::Vector(samples) => {
            assert_eq!(
                samples.len(),
                1,
                "expected single vector sample, got {samples:?}"
            );
            samples[0].value
        }
        other => panic!("expected PromEvalResult::Vector, got {other:?}"),
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn telemetry_slo_summary_quantiles_and_error_rate_invariants(
        specs in prop::collection::vec(arb_span_spec(), 1..=64),
    ) {
        let store = TelemetryStore::open_in_memory().expect("open in-memory store");
        let spans: Vec<SpanRecord> = specs
            .iter()
            .enumerate()
            .map(|(i, s)| SpanRecord {
                trace_id: format!("t-{i:04}"),
                span_id: format!("s-{i:04}"),
                service_name: "billing-api".to_string(),
                operation_name: format!("GET {}", s.route),
                http_route: Some(s.route.to_string()),
                status_code: s.status_code,
                duration_ms: s.duration_ms,
                is_error: s.is_error,
                attributes: BTreeMap::new(),
                recorded_at_utc: "2026-11-28T04:00:00Z".to_string(),
            })
            .collect();

        store.insert_spans(&spans).expect("insert spans");
        let summary = store
            .service_slo_summary("billing-api", spans.len() + 10)
            .expect("compute SLO summary");

        let expected_errors = specs
            .iter()
            .filter(|s| s.is_error || s.status_code >= 500)
            .count() as u64;
        let expected_rate = (expected_errors as f64) / (specs.len() as f64);
        let min_dur = specs
            .iter()
            .map(|s| s.duration_ms)
            .fold(f64::INFINITY, f64::min);
        let max_dur = specs
            .iter()
            .map(|s| s.duration_ms)
            .fold(0.0f64, f64::max);

        prop_assert_eq!(summary.total_spans, specs.len() as u64);
        prop_assert_eq!(summary.error_spans, expected_errors);
        prop_assert!((summary.error_rate - expected_rate).abs() < 1e-12);
        prop_assert!(0.0 <= summary.p50_ms);
        prop_assert!(summary.p50_ms <= summary.p95_ms);
        prop_assert!(summary.p95_ms <= summary.p99_ms);
        prop_assert!(summary.p50_ms >= min_dur - 1e-9);
        prop_assert!(summary.p99_ms <= max_dur + 1e-9);
    }

    #[test]
    fn alarm_engine_state_machine_firing_acknowledged_resolved_invariants(
        breach_spans_count in 5usize..=15usize,
        escalate_after in 60u64..=600u64,
        actor in "[a-z][a-z0-9._-]{2,15}",
    ) {
        let telemetry = TelemetryStore::open_in_memory().expect("telemetry store");
        let alarm_store = Arc::new(AlarmStore::open_in_memory().expect("alarm store"));
        let engine = AlarmEngine::new(Arc::clone(&alarm_store));

        engine
            .upsert_schedule(&OncallSchedule {
                schedule_id: "sched-core".to_string(),
                service: "core-api".to_string(),
                primary_actor: "primary@makefast.dev".to_string(),
                secondary_actor: "secondary@makefast.dev".to_string(),
                escalate_after_secs: escalate_after,
            })
            .expect("upsert schedule");

        let rule = SloAlertRule {
            rule_id: "rule-core-slo".to_string(),
            service: "core-api".to_string(),
            slo_target_availability: 0.99,
            max_error_rate: 0.05,
            max_p99_ms: 100.0,
            min_sample_count: 5,
            window_limit: 5,
            severity: RiskLevel::High,
        };

        // Phase 1: Ingest breaching spans -> Firing
        let bad_spans: Vec<SpanRecord> = (0..breach_spans_count)
            .map(|i| SpanRecord {
                trace_id: format!("bad-t-{i}"),
                span_id: format!("bad-s-{i}"),
                service_name: "core-api".to_string(),
                operation_name: "POST /pay".to_string(),
                http_route: Some("/pay".to_string()),
                status_code: 503,
                duration_ms: 420.0,
                is_error: true,
                attributes: BTreeMap::new(),
                recorded_at_utc: "2026-11-28T05:00:00Z".to_string(),
            })
            .collect();
        telemetry.insert_spans(&bad_spans).expect("insert bad spans");

        let active1 = engine
            .evaluate_service_rules(&telemetry, std::slice::from_ref(&rule))
            .expect("eval breach 1");
        prop_assert_eq!(active1.len(), 1);
        prop_assert_eq!(active1[0].state, AlarmState::Firing);
        prop_assert_eq!(active1[0].assigned_oncall.as_deref(), Some("primary@makefast.dev"));
        prop_assert!(format_cli_alarm_banner(&active1).is_some());

        // Re-evaluating idempotently keeps the exact same alarm_id
        let active2 = engine
            .evaluate_service_rules(&telemetry, std::slice::from_ref(&rule))
            .expect("eval breach 2");
        prop_assert_eq!(active2.len(), 1);
        prop_assert_eq!(&active2[0].alarm_id, &active1[0].alarm_id);

        // Phase 2: Firing -> Acknowledged
        let acked = engine
            .acknowledge_alarm(&active1[0].alarm_id, &actor)
            .expect("acknowledge alarm");
        prop_assert_eq!(acked.state, AlarmState::Acknowledged);
        prop_assert_eq!(acked.acknowledged_by.as_deref(), Some(actor.as_str()));
        prop_assert!(acked.acknowledged_at_utc.is_some());
        prop_assert!(format_cli_alarm_banner(std::slice::from_ref(&acked)).is_none());

        // Acknowledged alarm must NOT be escalated even far in the future.
        let escalated = engine
            .escalate_unacknowledged(chrono::Utc::now().timestamp() + (escalate_after as i64) * 5)
            .expect("escalate check");
        prop_assert!(escalated.is_empty());

        // Phase 3: Ingest newer healthy spans covering `window_limit` -> Resolved
        let good_spans: Vec<SpanRecord> = (0..5)
            .map(|i| SpanRecord {
                trace_id: format!("good-t-{i}"),
                span_id: format!("good-s-{i}"),
                service_name: "core-api".to_string(),
                operation_name: "POST /pay".to_string(),
                http_route: Some("/pay".to_string()),
                status_code: 200,
                duration_ms: 15.0,
                is_error: false,
                attributes: BTreeMap::new(),
                recorded_at_utc: "2026-11-28T05:05:00Z".to_string(),
            })
            .collect();
        telemetry.insert_spans(&good_spans).expect("insert good spans");

        let active_after_recovery = engine
            .evaluate_service_rules(&telemetry, std::slice::from_ref(&rule))
            .expect("eval recovery");
        prop_assert!(active_after_recovery.is_empty());

        let persisted = alarm_store
            .get_alarm(&active1[0].alarm_id)
            .expect("get alarm")
            .expect("alarm still persisted");
        prop_assert_eq!(persisted.state, AlarmState::Resolved);
    }

    #[test]
    fn promql_instant_evaluator_sum_count_avg_and_rate_match_arithmetic_oracle(
        values in prop::collection::vec(1.0f64..=500.0f64, 1..=6),
        c0 in 10.0f64..=1000.0f64,
        c_delta in 0.0f64..=500.0f64,
        dt_secs in 10i64..=120i64,
    ) {
        let store = TelemetryStore::open_in_memory().expect("open telemetry store");
        let base_ts_ms: i64 = 1_700_000_000_000;
        let eval_ts_ms: i64 = base_ts_ms + dt_secs * 1_000;
        let ts0_rfc = chrono::DateTime::from_timestamp_millis(base_ts_ms)
            .unwrap()
            .to_rfc3339();
        let ts1_rfc = chrono::DateTime::from_timestamp_millis(eval_ts_ms)
            .unwrap()
            .to_rfc3339();

        let mut points = Vec::new();
        for (idx, &val) in values.iter().enumerate() {
            let mut labels = BTreeMap::new();
            labels.insert("instance".to_string(), format!("node-{idx}"));
            points.push(MetricPoint {
                service_name: "worker-svc".to_string(),
                metric_name: "cpu_busy_pct".to_string(),
                labels,
                value: val,
                recorded_at_utc: ts1_rfc.clone(),
            });
        }

        // Counter series for `rate(jobs_done_total[5m])`
        let mut counter_labels = BTreeMap::new();
        counter_labels.insert("pool".to_string(), "primary".to_string());
        points.push(MetricPoint {
            service_name: "worker-svc".to_string(),
            metric_name: "jobs_done_total".to_string(),
            labels: counter_labels.clone(),
            value: c0,
            recorded_at_utc: ts0_rfc,
        });
        points.push(MetricPoint {
            service_name: "worker-svc".to_string(),
            metric_name: "jobs_done_total".to_string(),
            labels: counter_labels,
            value: c0 + c_delta,
            recorded_at_utc: ts1_rfc,
        });

        store.insert_metrics(&points).expect("insert metrics");

        let ref_sum: f64 = values.iter().sum();
        let ref_count = values.len() as f64;
        let ref_avg = ref_sum / ref_count;
        // Prometheus standard boundary-extrapolated `rate(jobs_done_total[5m])` oracle:
        // samples sit at `base_ts_ms` and `eval_ts_ms` (`duration_to_end = 0`, `range = 300s`).
        let sampled_secs = dt_secs as f64;
        let window_secs = 300.0_f64;
        let mut dur_to_start = window_secs - sampled_secs;
        if c_delta > 0.0 && c0 >= 0.0 {
            let dur_to_zero = sampled_secs * (c0 / c_delta);
            if dur_to_zero < dur_to_start {
                dur_to_start = dur_to_zero;
            }
        }
        let threshold = sampled_secs * 1.1;
        let extrap_start = if dur_to_start < threshold {
            dur_to_start
        } else {
            sampled_secs / 2.0
        };
        let ref_rate = (c_delta * ((sampled_secs + extrap_start) / sampled_secs)) / window_secs;

        let prom_sum = extract_single_vector_value(
            evaluate_promql_instant(&store, "sum(cpu_busy_pct)", Some(eval_ts_ms)).expect("sum"),
        );
        let prom_count = extract_single_vector_value(
            evaluate_promql_instant(&store, "count(cpu_busy_pct)", Some(eval_ts_ms)).expect("count"),
        );
        let prom_avg = extract_single_vector_value(
            evaluate_promql_instant(&store, "avg(cpu_busy_pct)", Some(eval_ts_ms)).expect("avg"),
        );
        let prom_ratio = extract_single_vector_value(
            evaluate_promql_instant(
                &store,
                "sum(cpu_busy_pct) / count(cpu_busy_pct)",
                Some(eval_ts_ms),
            )
            .expect("sum/count"),
        );
        let prom_rate = extract_single_vector_value(
            evaluate_promql_instant(&store, "rate(jobs_done_total[5m])", Some(eval_ts_ms))
                .expect("rate"),
        );

        prop_assert!((prom_sum - ref_sum).abs() < 1e-6);
        prop_assert!((prom_count - ref_count).abs() < 1e-9);
        prop_assert!((prom_avg - ref_avg).abs() < 1e-6);
        prop_assert!((prom_ratio - prom_avg).abs() < 1e-6);
        prop_assert!(
            (prom_rate - ref_rate).abs() < 1e-6,
            "rate mismatch: prom={} vs oracle={}",
            prom_rate,
            ref_rate
        );
    }
}

// ===========================================================================
// Differential Test 1: OTLP HTTP/1.1 JSON vs HTTP/1.1 Protobuf vs HTTP/2 gRPC
// ===========================================================================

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

async fn send_http1(
    addr: SocketAddr,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    body: impl Into<Bytes>,
) -> (StatusCode, Bytes) {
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
        .body(Full::new(body.into()))
        .expect("build http1 request");
    let resp = sender.send_request(req).await.expect("send http1 request");
    let status = resp.status();
    let body = resp
        .into_body()
        .collect()
        .await
        .expect("read http1 body")
        .to_bytes();
    (status, body)
}

async fn send_h2c(
    addr: SocketAddr,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> (StatusCode, Version, Bytes) {
    let stream = TcpStream::connect(addr).await.expect("connect h2c");
    let _ = stream.set_nodelay(true);
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http2::handshake(TokioExecutor::new(), io)
        .await
        .expect("h2c handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let mut builder = Request::builder()
        .method(method)
        .uri(format!("http://{addr}{path}"))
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
    let body = resp
        .into_body()
        .collect()
        .await
        .expect("read h2 body")
        .to_bytes();
    (status, version, body)
}

struct CanonicalTestSpan {
    trace_byte: u8,
    span_byte: u8,
    name: &'static str,
    route: &'static str,
    status_code: u16,
    start_ns: u64,
    dur_ms: u64,
}

#[tokio::test]
async fn otlp_http1_json_vs_http1_proto_vs_h2c_grpc_differential_parity() {
    let service = "checkout-diff";
    let base_ns: u64 = 1_700_000_100_000_000_000;
    let eval_ts_ms: i64 = 1_700_000_200_000;

    let batch = [
        CanonicalTestSpan {
            trace_byte: 0x11,
            span_byte: 0x01,
            name: "POST /v1/checkout",
            route: "/v1/checkout",
            status_code: 200,
            start_ns: base_ns,
            dur_ms: 20,
        },
        CanonicalTestSpan {
            trace_byte: 0x12,
            span_byte: 0x02,
            name: "POST /v1/checkout",
            route: "/v1/checkout",
            status_code: 200,
            start_ns: base_ns + 1_000_000_000,
            dur_ms: 45,
        },
        CanonicalTestSpan {
            trace_byte: 0x13,
            span_byte: 0x03,
            name: "GET /v1/cart",
            route: "/v1/cart",
            status_code: 200,
            start_ns: base_ns + 2_000_000_000,
            dur_ms: 85,
        },
        CanonicalTestSpan {
            trace_byte: 0x14,
            span_byte: 0x04,
            name: "POST /v1/checkout",
            route: "/v1/checkout",
            status_code: 503,
            start_ns: base_ns + 3_000_000_000,
            dur_ms: 350,
        },
        CanonicalTestSpan {
            trace_byte: 0x15,
            span_byte: 0x05,
            name: "POST /v1/checkout",
            route: "/v1/checkout",
            status_code: 502,
            start_ns: base_ns + 4_000_000_000,
            dur_ms: 620,
        },
        CanonicalTestSpan {
            trace_byte: 0x16,
            span_byte: 0x06,
            name: "GET /v1/cart",
            route: "/v1/cart",
            status_code: 200,
            start_ns: base_ns + 5_000_000_000,
            dur_ms: 120,
        },
    ];

    // Build equivalent OTLP JSON and OTLP Protobuf payloads for the exact same batch.
    let json_spans: Vec<Value> = batch
        .iter()
        .map(|s| {
            let end_ns = s.start_ns + s.dur_ms * 1_000_000;
            let is_err = s.status_code >= 500;
            json!({
                "traceId": hex::encode([s.trace_byte; 16]),
                "spanId": hex::encode([s.span_byte; 8]),
                "name": s.name,
                "startTimeUnixNano": s.start_ns.to_string(),
                "endTimeUnixNano": end_ns.to_string(),
                "attributes": [
                    { "key": "http.route", "value": { "stringValue": s.route } },
                    { "key": "http.response.status_code", "value": { "intValue": s.status_code } }
                ],
                "status": { "code": if is_err { 2 } else { 1 } }
            })
        })
        .collect();
    let otlp_json_bytes = serde_json::to_vec(&json!({
        "resourceSpans": [{
            "resource": {
                "attributes": [{ "key": "service.name", "value": { "stringValue": service } }]
            },
            "scopeSpans": [{ "spans": json_spans }]
        }]
    }))
    .expect("serialize OTLP JSON");

    let proto_spans: Vec<ProtoSpan> = batch
        .iter()
        .map(|s| {
            let end_ns = s.start_ns + s.dur_ms * 1_000_000;
            let is_err = s.status_code >= 500;
            ProtoSpan {
                trace_id: vec![s.trace_byte; 16],
                span_id: vec![s.span_byte; 8],
                name: s.name.to_string(),
                start_time_unix_nano: s.start_ns,
                end_time_unix_nano: end_ns,
                attributes: vec![
                    kv_str("http.route", s.route),
                    kv_int("http.response.status_code", i64::from(s.status_code)),
                ],
                status: Some(ProtoStatus {
                    message: String::new(),
                    code: if is_err {
                        status::StatusCode::Error as i32
                    } else {
                        status::StatusCode::Ok as i32
                    },
                }),
                ..Default::default()
            }
        })
        .collect();
    let proto_req = ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: Some(Resource {
                attributes: vec![kv_str("service.name", service)],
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
    let proto_bytes = proto_req.encode_to_vec();
    let grpc_bytes = encode_grpc_frame(&proto_bytes).expect("encode gRPC frame");

    // Spin up 3 fresh independent TelemetryGatewayServer instances
    let store_json = Arc::new(TelemetryStore::open_in_memory().unwrap());
    let store_proto = Arc::new(TelemetryStore::open_in_memory().unwrap());
    let store_grpc = Arc::new(TelemetryStore::open_in_memory().unwrap());

    let h_json = Arc::new(TelemetryGatewayServer::new(Arc::clone(&store_json)))
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let h_proto = Arc::new(TelemetryGatewayServer::new(Arc::clone(&store_proto)))
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let h_grpc = Arc::new(TelemetryGatewayServer::new(Arc::clone(&store_grpc)))
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();

    // 1. Ingest via HTTP/1.1 JSON
    let (st_json, _) = send_http1(
        h_json.local_addr(),
        Method::POST,
        "/v1/traces",
        &[("content-type", "application/json")],
        otlp_json_bytes,
    )
    .await;
    assert_eq!(st_json, StatusCode::OK);

    // 2. Ingest via HTTP/1.1 Protobuf
    let (st_proto, _) = send_http1(
        h_proto.local_addr(),
        Method::POST,
        "/v1/traces",
        &[("content-type", "application/x-protobuf")],
        proto_bytes,
    )
    .await;
    assert_eq!(st_proto, StatusCode::OK);

    // 3. Ingest via HTTP/2 (`h2c`) gRPC
    let (st_grpc, ver_grpc, _) = send_h2c(
        h_grpc.local_addr(),
        Method::POST,
        GRPC_TRACE_EXPORT_PATH,
        &[("content-type", "application/grpc+proto")],
        grpc_bytes,
    )
    .await;
    assert_eq!(st_grpc, StatusCode::OK);
    assert_eq!(ver_grpc, Version::HTTP_2);

    // Compare stored span counts, SLO summaries, and PromQL outputs across all 3 transports!
    let slo_json = store_json.service_slo_summary(service, 100).unwrap();
    let slo_proto = store_proto.service_slo_summary(service, 100).unwrap();
    let slo_grpc = store_grpc.service_slo_summary(service, 100).unwrap();

    assert_eq!(slo_json.total_spans, batch.len() as u64);
    assert_eq!(slo_json, slo_proto);
    assert_eq!(slo_json, slo_grpc);

    for query in [
        format!(r#"sum(http_requests_total{{service="{service}"}})"#),
        format!(r#"sum(http_request_errors_total{{service="{service}"}})"#),
        format!(
            r#"histogram_quantile(0.95, sum by (le) (rate(http_request_duration_ms_bucket{{service="{service}"}}[5m])))"#
        ),
    ] {
        let q_json = evaluate_promql_instant(&store_json, &query, Some(eval_ts_ms))
            .unwrap()
            .to_prometheus_api_json();
        let q_proto = evaluate_promql_instant(&store_proto, &query, Some(eval_ts_ms))
            .unwrap()
            .to_prometheus_api_json();
        let q_grpc = evaluate_promql_instant(&store_grpc, &query, Some(eval_ts_ms))
            .unwrap()
            .to_prometheus_api_json();
        assert_eq!(q_json, q_proto, "JSON vs Protobuf mismatch for `{query}`");
        assert_eq!(q_json, q_grpc, "JSON vs h2c gRPC mismatch for `{query}`");
    }

    h_json.shutdown().await;
    h_proto.shutdown().await;
    h_grpc.shutdown().await;
}

// ===========================================================================
// Differential Test 2: AwsEmulatorServer live vs save_to_dir -> open_from_dir
// ===========================================================================

#[tokio::test]
async fn aws_emulator_live_vs_snapshot_restored_s3_dynamodb_sqs_differential_equality() {
    let live = Arc::new(AwsEmulatorServer::new());
    let live_handle = Arc::clone(&live)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start live AWS emulator");
    let live_addr = live_handle.local_addr();

    // 1. Seed S3 bucket + objects
    let (st, _) = send_http1(live_addr, Method::PUT, "/diff-artifacts", &[], Bytes::new()).await;
    assert_eq!(st, StatusCode::OK);
    for (key, payload) in [
        ("releases/v1.json", br#"{"version":1,"ok":true}"#.as_slice()),
        ("releases/v2.bin", &[0xDE, 0xAD, 0xBE, 0xEF, 0x42]),
    ] {
        let (st, _) = send_http1(
            live_addr,
            Method::PUT,
            &format!("/diff-artifacts/{key}"),
            &[],
            Bytes::copy_from_slice(payload),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    // 2. Seed DynamoDB table + items
    let (st, _) = send_http1(
        live_addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", "DynamoDB_20120810.CreateTable"),
        ],
        serde_json::to_vec(&json!({
            "TableName": "LedgerState",
            "KeySchema": [{ "AttributeName": "pk", "KeyType": "HASH" }]
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    for (pk, amount) in [("acct-1", "1250"), ("acct-2", "9900")] {
        let (st, _) = send_http1(
            live_addr,
            Method::POST,
            "/",
            &[
                ("content-type", "application/x-amz-json-1.0"),
                ("x-amz-target", "DynamoDB_20120810.PutItem"),
            ],
            serde_json::to_vec(&json!({
                "TableName": "LedgerState",
                "Item": {
                    "pk": { "S": pk },
                    "balance_cents": { "N": amount }
                }
            }))
            .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    // 3. Seed SQS queue + messages
    let (st, q_body) = send_http1(
        live_addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", "AmazonSQS.CreateQueue"),
        ],
        serde_json::to_vec(&json!({ "QueueName": "jobs-diff" })).unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let queue_url = serde_json::from_slice::<Value>(&q_body).unwrap()["QueueUrl"]
        .as_str()
        .unwrap()
        .to_string();

    for msg in ["job-alpha", "job-beta"] {
        let (st, _) = send_http1(
            live_addr,
            Method::POST,
            "/",
            &[
                ("content-type", "application/x-amz-json-1.0"),
                ("x-amz-target", "AmazonSQS.SendMessage"),
            ],
            serde_json::to_vec(&json!({
                "QueueUrl": queue_url,
                "MessageBody": msg
            }))
            .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    // Snapshot to disk and restore into a brand new `AwsEmulatorServer`!
    let snap_dir = tempdir().expect("tempdir");
    live.save_to_dir(snap_dir.path()).expect("save_to_dir");
    let restored =
        Arc::new(AwsEmulatorServer::open_from_dir(snap_dir.path()).expect("open_from_dir"));
    let restored_handle = restored
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start restored AWS emulator");
    let restored_addr = restored_handle.local_addr();

    // Differential comparison: S3 ListObjectsV2 & GET objects
    let (s1, l1) = send_http1(
        live_addr,
        Method::GET,
        "/diff-artifacts?list-type=2",
        &[],
        Bytes::new(),
    )
    .await;
    let (s2, l2) = send_http1(
        restored_addr,
        Method::GET,
        "/diff-artifacts?list-type=2",
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(s1, StatusCode::OK);
    assert_eq!(s1, s2);
    assert_eq!(l1, l2);

    for key in ["releases/v1.json", "releases/v2.bin"] {
        let (st1, b1) = send_http1(
            live_addr,
            Method::GET,
            &format!("/diff-artifacts/{key}"),
            &[],
            Bytes::new(),
        )
        .await;
        let (st2, b2) = send_http1(
            restored_addr,
            Method::GET,
            &format!("/diff-artifacts/{key}"),
            &[],
            Bytes::new(),
        )
        .await;
        assert_eq!(st1, StatusCode::OK);
        assert_eq!(st1, st2);
        assert_eq!(b1, b2);
    }

    // Differential comparison: DynamoDB Scan & GetItem
    let scan_payload = serde_json::to_vec(&json!({ "TableName": "LedgerState" })).unwrap();
    let (ds1, db1) = send_http1(
        live_addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", "DynamoDB_20120810.Scan"),
        ],
        scan_payload.clone(),
    )
    .await;
    let (ds2, db2) = send_http1(
        restored_addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", "DynamoDB_20120810.Scan"),
        ],
        scan_payload,
    )
    .await;
    assert_eq!(ds1, StatusCode::OK);
    assert_eq!(ds1, ds2);
    assert_eq!(
        serde_json::from_slice::<Value>(&db1).unwrap(),
        serde_json::from_slice::<Value>(&db2).unwrap()
    );

    // Differential comparison: SQS ReceiveMessage returns identical ordered message bodies
    let recv_payload = serde_json::to_vec(&json!({
        "QueueUrl": queue_url,
        "MaxNumberOfMessages": 10,
        "VisibilityTimeout": 30
    }))
    .unwrap();
    let (qs1, qb1) = send_http1(
        live_addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", "AmazonSQS.ReceiveMessage"),
        ],
        recv_payload.clone(),
    )
    .await;
    let (qs2, qb2) = send_http1(
        restored_addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", "AmazonSQS.ReceiveMessage"),
        ],
        recv_payload,
    )
    .await;
    assert_eq!(qs1, StatusCode::OK);
    assert_eq!(qs1, qs2);
    let bodies_live: Vec<String> = serde_json::from_slice::<Value>(&qb1).unwrap()["Messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["Body"].as_str().unwrap().to_string())
        .collect();
    let bodies_restored: Vec<String> = serde_json::from_slice::<Value>(&qb2).unwrap()["Messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["Body"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(bodies_live, vec!["job-alpha", "job-beta"]);
    assert_eq!(bodies_live, bodies_restored);

    restored_handle.shutdown().await;
    live_handle.shutdown().await;
}
