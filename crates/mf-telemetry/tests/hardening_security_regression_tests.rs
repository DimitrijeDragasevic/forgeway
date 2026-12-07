//! Security regression and property tests for `mf-telemetry` hardening:
//! - PromQL unary `+`, subquery CPU DoS budget & depth caps, `histogram_quantile` NaN,
//!   `topk`/`bottomk` NaN vs `±Inf`, `rate()` boundary extrapolation & counter zero-cap,
//!   and `OneToOne` vector matching cardinality enforcement.
//! - OTLP record/attribute/bucket caps (quadratic RAM amplification defense) & JSON
//!   `histogram`/`exponentialHistogram` parsing.
//! - SQLite retention pruning + `wal_checkpoint(TRUNCATE)` & `skip_sqlite_when_clickhouse`.
//! - ClickHouse URL validation, disabled HTTP redirects, 64 KiB error cap, and `async_insert=1`.
//! - AWS Emulator DynamoDB `ConditionExpression` & `UpdateItem`, S3 `+` path preservation,
//!   STS `AssumeRoleWithWebIdentity` JWT/ARN validation & `OsRng` credentials, KMS `DescribeKey`
//!   disabled state & 4 KiB plaintext limit, `s3_manifest.json` `0o600` permissions & symlink
//!   rejection across ancestors + leaf.
//! - Prometheus scraper SSRF cloud metadata / link-local blocking & localhost allowlist.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::{STANDARD as BASE64_STD, URL_SAFE_NO_PAD};
use base64::Engine;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_telemetry::{
    convert_metrics_export_request, convert_trace_export_request, evaluate_promql_instant,
    evaluate_promql_range, parse_otlp_metrics_json, parse_otlp_traces_json,
    scrape_prometheus_endpoint, validate_clickhouse_endpoint, AwsEmulatorServer, ClickHouseClient,
    ClickHouseConfig, LogRecord, MetricPoint, PromEvalResult, SpanRecord, TelemetryError,
    TelemetryGatewayServer, TelemetryStore, MAX_OTLP_HISTOGRAM_BUCKETS,
};
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{any_value, AnyValue, KeyValue};
use opentelemetry_proto::tonic::metrics::v1::{
    metric, Histogram, HistogramDataPoint, Metric, ResourceMetrics, ScopeMetrics,
};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span as ProtoSpan};
use proptest::prelude::*;
use serde_json::{json, Value};
use tokio::net::{TcpListener, TcpStream};

struct RawHttpResponse {
    status: u16,
    body: Bytes,
}

async fn send_http_request(
    addr: SocketAddr,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    body: impl Into<Bytes>,
) -> RawHttpResponse {
    let stream = TcpStream::connect(addr).await.expect("connect tcp");
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("http1 handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let mut req_builder = Request::builder()
        .method(method)
        .uri(path)
        .header("host", addr.to_string());
    for (k, v) in headers {
        req_builder = req_builder.header(*k, *v);
    }
    let req = req_builder.body(Full::new(body.into())).unwrap();
    let resp = sender.send_request(req).await.expect("send request");
    let status = resp.status().as_u16();
    let resp_body = resp.into_body().collect().await.unwrap().to_bytes();
    RawHttpResponse {
        status,
        body: resp_body,
    }
}

fn rfc3339_secs(secs: i64) -> String {
    DateTime::<Utc>::from_timestamp(secs, 0)
        .unwrap()
        .to_rfc3339()
}

fn kv_str(k: &str, v: &str) -> KeyValue {
    KeyValue {
        key: k.to_string(),
        key_strindex: 0,
        value: Some(AnyValue {
            value: Some(any_value::Value::StringValue(v.to_string())),
        }),
    }
}

// ===========================================================================
// 1. PromQL Security & Correctness Regression Tests
// ===========================================================================

#[test]
fn promql_unary_plus_preserves_scalar_and_vector_values() {
    let store = TelemetryStore::open_in_memory().unwrap();
    store
        .insert_metrics(&[MetricPoint {
            service_name: "svc".to_string(),
            metric_name: "temp_celsius".to_string(),
            labels: BTreeMap::new(),
            value: 42.5,
            recorded_at_utc: rfc3339_secs(1_700_000_000),
        }])
        .unwrap();

    let ts = Some(1_700_000_000_000);
    assert_eq!(
        evaluate_promql_instant(&store, "+5", ts).unwrap(),
        PromEvalResult::Scalar {
            timestamp_ms: 1_700_000_000_000,
            value: 5.0,
        }
    );
    assert_eq!(
        evaluate_promql_instant(&store, "+(10 + 5)", ts).unwrap(),
        PromEvalResult::Scalar {
            timestamp_ms: 1_700_000_000_000,
            value: 15.0,
        }
    );
    assert_eq!(
        evaluate_promql_instant(&store, "-5", ts).unwrap(),
        PromEvalResult::Scalar {
            timestamp_ms: 1_700_000_000_000,
            value: -5.0,
        }
    );

    let PromEvalResult::Vector(pos_vec) =
        evaluate_promql_instant(&store, "+temp_celsius", ts).unwrap()
    else {
        panic!("expected vector");
    };
    assert_eq!(pos_vec.len(), 1);
    assert!((pos_vec[0].value - 42.5).abs() < 1e-9);

    let PromEvalResult::Vector(neg_vec) =
        evaluate_promql_instant(&store, "-temp_celsius", ts).unwrap()
    else {
        panic!("expected vector");
    };
    assert_eq!(neg_vec.len(), 1);
    assert!((neg_vec[0].value + 42.5).abs() < 1e-9);
    assert!(!neg_vec[0].metric.contains_key("__name__"));
}

#[test]
fn promql_nested_subquery_dos_and_recursion_depth_are_rejected() {
    let store = TelemetryStore::open_in_memory().unwrap();
    store
        .insert_metrics(&[MetricPoint {
            service_name: "svc".to_string(),
            metric_name: "up".to_string(),
            labels: BTreeMap::new(),
            value: 1.0,
            recorded_at_utc: rfc3339_secs(1_700_000_000),
        }])
        .unwrap();

    // 1000 x 1000 = 1,000,000 subquery steps exceeds 250,000 cumulative eval budget
    let nested_dos = "max_over_time((max_over_time(up[1000s:1s]))[1000s:1s])";
    let err = evaluate_promql_instant(&store, nested_dos, Some(1_700_000_000_000))
        .expect_err("nested subquery exponential DoS must be rejected");
    assert!(
        err.to_string().contains("evaluation budget"),
        "unexpected error: {err}"
    );

    // query_range calling a heavy subquery also shares cumulative eval budget
    let range_dos = evaluate_promql_range(
        &store,
        "max_over_time(up[1000s:1s])",
        1_700_000_000_000,
        1_700_001_000_000,
        1_000,
    )
    .expect_err("query_range + subquery exceeding eval budget must be rejected");
    assert!(
        range_dos.to_string().contains("evaluation budget"),
        "unexpected error: {range_dos}"
    );

    // Deeply nested parentheses > 64 recursion depth must be rejected cleanly
    let deep_parens = format!("{}1{}", "(".repeat(70), ")".repeat(70));
    let depth_err = evaluate_promql_instant(&store, &deep_parens, Some(1_700_000_000_000))
        .expect_err("deeply nested expression must exceed depth cap");
    assert!(
        depth_err.to_string().contains("recursion depth"),
        "unexpected error: {depth_err}"
    );
}

#[test]
fn promql_histogram_quantile_propagates_nan_bucket() {
    let store = TelemetryStore::open_in_memory().unwrap();
    let ts = rfc3339_secs(1_700_000_000);
    // Construct histogram buckets where the `le="0.5"` bucket has value 0 and we force NaN
    // via `my_bucket / (my_bucket - my_bucket)` on one bucket or `0 / 0`.
    let mut pts = Vec::new();
    for (le, val, denom) in [
        ("0.1", 10.0, 1.0),
        ("0.5", 0.0, 0.0), // 0 / 0 => NaN
        ("1.0", 30.0, 1.0),
        ("+Inf", 30.0, 1.0),
    ] {
        let mut labels = BTreeMap::new();
        labels.insert("le".to_string(), le.to_string());
        pts.push(MetricPoint {
            service_name: "api".to_string(),
            metric_name: "lat_bucket".to_string(),
            labels: labels.clone(),
            value: val,
            recorded_at_utc: ts.clone(),
        });
        pts.push(MetricPoint {
            service_name: "api".to_string(),
            metric_name: "lat_denom".to_string(),
            labels,
            value: denom,
            recorded_at_utc: ts.clone(),
        });
    }
    store.insert_metrics(&pts).unwrap();

    let res = evaluate_promql_instant(
        &store,
        "histogram_quantile(0.5, lat_bucket / lat_denom)",
        Some(1_700_000_000_000),
    )
    .unwrap();
    let PromEvalResult::Vector(v) = res else {
        panic!("expected vector");
    };
    assert_eq!(v.len(), 1);
    assert!(
        v[0].value.is_nan(),
        "histogram_quantile with a NaN bucket must return NaN, got {}",
        v[0].value
    );
}

#[test]
fn promql_topk_and_bottomk_demote_nan_below_infinities() {
    let store = TelemetryStore::open_in_memory().unwrap();
    let ts = rfc3339_secs(1_700_000_000);
    let mut pts = Vec::new();
    // Create 4 series:
    //   a: 0 / 0 = NaN
    //   b: 1 / 0 = +Inf
    //   c: -1 / 0 = -Inf
    //   d: 10 / 1 = 10
    for (id, num, den) in [
        ("nan_s", 0.0, 0.0),
        ("pos_inf", 1.0, 0.0),
        ("neg_inf", -1.0, 0.0),
        ("finite", 10.0, 1.0),
    ] {
        let mut labels = BTreeMap::new();
        labels.insert("id".to_string(), id.to_string());
        pts.push(MetricPoint {
            service_name: "svc".to_string(),
            metric_name: "num".to_string(),
            labels: labels.clone(),
            value: num,
            recorded_at_utc: ts.clone(),
        });
        pts.push(MetricPoint {
            service_name: "svc".to_string(),
            metric_name: "den".to_string(),
            labels,
            value: den,
            recorded_at_utc: ts.clone(),
        });
    }
    store.insert_metrics(&pts).unwrap();

    let PromEvalResult::Vector(top1) =
        evaluate_promql_instant(&store, "topk(1, num / den)", Some(1_700_000_000_000)).unwrap()
    else {
        panic!("expected vector");
    };
    assert_eq!(top1.len(), 1);
    assert_eq!(
        top1[0].metric.get("id").map(String::as_str),
        Some("pos_inf")
    );
    assert!(top1[0].value.is_infinite() && top1[0].value.is_sign_positive());

    let PromEvalResult::Vector(bot1) =
        evaluate_promql_instant(&store, "bottomk(1, num / den)", Some(1_700_000_000_000)).unwrap()
    else {
        panic!("expected vector");
    };
    assert_eq!(bot1.len(), 1);
    assert_eq!(
        bot1[0].metric.get("id").map(String::as_str),
        Some("neg_inf")
    );
    assert!(bot1[0].value.is_infinite() && bot1[0].value.is_sign_negative());
}

#[test]
fn promql_rate_boundary_extrapolation_and_counter_zero_cap() {
    let store = TelemetryStore::open_in_memory().unwrap();
    // Window [1000s, 1060s] (60s).
    // Series A (high starting value): samples at 1010s=100, 1030s=120, 1050s=140.
    //   sampled=40s, delta=40, avg_gap=20s, threshold=22s.
    //   dur_to_start=10s (<22s, zero-cap = 40*(100/40)=100s > 10s), dur_to_end=10s (<22s).
    //   extrapolated_increase = 40 * (60/40) = 60 -> rate = 60 / 60 = 1.0/s.
    // Series B (near-zero start): samples at 1010s=2, 1030s=22, 1050s=42.
    //   dur_to_start=10s, zero-cap = 40*(2/40)=2s < 10s -> dur_to_start=2s!
    //   dur_to_end=10s -> extrapolate_to = 40 + 2 + 10 = 52s.
    //   extrapolated_increase = 40 * (52/40) = 52 -> rate = 52 / 60 = 0.8666666...
    let mut pts = Vec::new();
    for (series_id, samples) in [
        ("steady", [(1010, 100.0), (1030, 120.0), (1050, 140.0)]),
        ("zero_cap", [(1010, 2.0), (1030, 22.0), (1050, 42.0)]),
    ] {
        for (ts_s, val) in samples {
            let mut labels = BTreeMap::new();
            labels.insert("kind".to_string(), series_id.to_string());
            pts.push(MetricPoint {
                service_name: "svc".to_string(),
                metric_name: "req_total".to_string(),
                labels,
                value: val,
                recorded_at_utc: rfc3339_secs(ts_s),
            });
        }
    }
    store.insert_metrics(&pts).unwrap();

    let PromEvalResult::Vector(v) =
        evaluate_promql_instant(&store, "rate(req_total[1m])", Some(1_060_000)).unwrap()
    else {
        panic!("expected vector");
    };
    let by_kind: BTreeMap<String, f64> = v
        .into_iter()
        .map(|s| (s.metric["kind"].clone(), s.value))
        .collect();
    assert!((by_kind["steady"] - 1.0).abs() < 1e-6);
    assert!((by_kind["zero_cap"] - (52.0 / 60.0)).abs() < 1e-6);
}

#[test]
fn promql_one_to_one_rejects_duplicate_match_groups() {
    let store = TelemetryStore::open_in_memory().unwrap();
    let ts = rfc3339_secs(1_700_000_000);
    let mut pts = Vec::new();
    for (inst, val) in [("i1", 10.0), ("i2", 20.0)] {
        let mut labels = BTreeMap::new();
        labels.insert("instance".to_string(), inst.to_string());
        pts.push(MetricPoint {
            service_name: "api".to_string(),
            metric_name: "lhs_metric".to_string(),
            labels,
            value: val,
            recorded_at_utc: ts.clone(),
        });
    }
    pts.push(MetricPoint {
        service_name: "api".to_string(),
        metric_name: "rhs_metric".to_string(),
        labels: BTreeMap::new(),
        value: 2.0,
        recorded_at_utc: ts,
    });
    store.insert_metrics(&pts).unwrap();

    // Left has 2 series matching `on(service)` without `group_left` -> must fail!
    let err_left = evaluate_promql_instant(
        &store,
        "lhs_metric / on(service) rhs_metric",
        Some(1_700_000_000_000),
    )
    .expect_err("OneToOne with duplicate left match group must fail");
    assert!(err_left.to_string().contains("duplicate"));

    // Right has 2 series matching `on(service)` without `group_right` -> must fail!
    let err_right = evaluate_promql_instant(
        &store,
        "rhs_metric / on(service) lhs_metric",
        Some(1_700_000_000_000),
    )
    .expect_err("OneToOne with duplicate right match group must fail");
    assert!(err_right.to_string().contains("duplicate"));

    // Explicit `group_left` succeeds!
    let PromEvalResult::Vector(ok_vec) = evaluate_promql_instant(
        &store,
        "lhs_metric / on(service) group_left rhs_metric",
        Some(1_700_000_000_000),
    )
    .unwrap() else {
        panic!("expected vector");
    };
    assert_eq!(ok_vec.len(), 2);
}

proptest! {
    #[test]
    fn promql_rate_extrapolation_is_bounded_and_non_negative(
        start_offset in 0i64..=15i64,
        end_offset in 0i64..=15i64,
        c0 in 0.0f64..=500.0f64,
        delta in 0.0f64..=500.0f64,
    ) {
        let store = TelemetryStore::open_in_memory().unwrap();
        let win_start = 1_000i64;
        let win_end = 1_060i64;
        let t0 = win_start + start_offset;
        let t2 = win_end - end_offset;
        let t1 = (t0 + t2) / 2;
        prop_assume!(t0 < t1 && t1 < t2);

        store.insert_metrics(&[
            MetricPoint {
                service_name: "svc".to_string(),
                metric_name: "cnt_total".to_string(),
                labels: BTreeMap::new(),
                value: c0,
                recorded_at_utc: rfc3339_secs(t0),
            },
            MetricPoint {
                service_name: "svc".to_string(),
                metric_name: "cnt_total".to_string(),
                labels: BTreeMap::new(),
                value: c0 + delta * 0.5,
                recorded_at_utc: rfc3339_secs(t1),
            },
            MetricPoint {
                service_name: "svc".to_string(),
                metric_name: "cnt_total".to_string(),
                labels: BTreeMap::new(),
                value: c0 + delta,
                recorded_at_utc: rfc3339_secs(t2),
            },
        ]).unwrap();

        let PromEvalResult::Vector(v) =
            evaluate_promql_instant(&store, "rate(cnt_total[1m])", Some(win_end * 1_000)).unwrap()
        else {
            panic!("expected vector");
        };
        prop_assert_eq!(v.len(), 1);
        let rate = v[0].value;
        prop_assert!(rate.is_finite() && rate >= 0.0);
        // Extrapolated increase over 60s never exceeds slope * 60s (up to fp epsilon)
        let sampled_rate = delta / ((t2 - t0) as f64);
        prop_assert!(rate <= sampled_rate + 1e-6);
    }
}

// ===========================================================================
// 2. OTLP Caps, Quadratic Amplification Defense & JSON Histogram Parsing
// ===========================================================================

#[test]
fn otlp_proto_and_json_block_quadratic_attribute_amplification_and_bucket_bombs() {
    // 1. Protobuf trace quadratic RAM amplification: 500 resource attrs x 250 spans = 125,000 > 100,000
    let resource_attrs: Vec<KeyValue> = (0..500)
        .map(|i| kv_str(&format!("res.key.{i}"), "val"))
        .collect();
    let spans: Vec<ProtoSpan> = (0..250)
        .map(|i| ProtoSpan {
            trace_id: vec![1u8; 16],
            span_id: (i as u64 + 1).to_be_bytes().to_vec(),
            name: "op".to_string(),
            ..Default::default()
        })
        .collect();
    let trace_req = ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: Some(Resource {
                attributes: resource_attrs,
                ..Default::default()
            }),
            scope_spans: vec![ScopeSpans {
                spans,
                ..Default::default()
            }],
            ..Default::default()
        }],
    };
    let err = convert_trace_export_request(&trace_req)
        .expect_err("quadratic attribute amplification must be rejected");
    assert!(matches!(err, TelemetryError::PayloadTooLarge(_)));

    // 2. Protobuf histogram bucket cap (> 1,024 buckets)
    let too_many_bounds: Vec<f64> = (0..=MAX_OTLP_HISTOGRAM_BUCKETS).map(|i| i as f64).collect();
    let too_many_counts: Vec<u64> = vec![1; too_many_bounds.len() + 1];
    let hist_req = ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics {
            resource: Some(Resource {
                attributes: vec![kv_str("service.name", "svc")],
                ..Default::default()
            }),
            scope_metrics: vec![ScopeMetrics {
                metrics: vec![Metric {
                    name: "huge_hist".to_string(),
                    data: Some(metric::Data::Histogram(Histogram {
                        data_points: vec![HistogramDataPoint {
                            explicit_bounds: too_many_bounds,
                            bucket_counts: too_many_counts,
                            count: 2000,
                            ..Default::default()
                        }],
                        aggregation_temporality: 2,
                    })),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
    };
    let hist_err = convert_metrics_export_request(&hist_req)
        .expect_err("oversized histogram buckets must be rejected");
    assert!(matches!(hist_err, TelemetryError::PayloadTooLarge(_)));

    // 3. OTLP/JSON quadratic amplification check
    let json_attrs: Vec<Value> = (0..500)
        .map(|i| json!({ "key": format!("k{i}"), "value": { "stringValue": "v" } }))
        .collect();
    let json_spans: Vec<Value> = (0..250)
        .map(|i| json!({ "traceId": "01020304", "spanId": format!("sp{i}"), "name": "op" }))
        .collect();
    let json_payload = serde_json::to_vec(&json!({
        "resourceSpans": [{
            "resource": { "attributes": json_attrs },
            "scopeSpans": [{ "spans": json_spans }]
        }]
    }))
    .unwrap();
    let json_err = parse_otlp_traces_json(&json_payload)
        .expect_err("OTLP JSON attribute amplification must be rejected");
    assert!(matches!(json_err, TelemetryError::PayloadTooLarge(_)));
}

#[test]
fn otlp_json_parses_histogram_and_exponential_histogram_metrics() {
    let payload = serde_json::to_vec(&json!({
        "resourceMetrics": [{
            "resource": {
                "attributes": [{ "key": "service.name", "value": { "stringValue": "checkout" } }]
            },
            "scopeMetrics": [{
                "metrics": [
                    {
                        "name": "http_server_duration",
                        "histogram": {
                            "dataPoints": [{
                                "timeUnixNano": "1700000010000000000",
                                "count": "10",
                                "sum": 4.25,
                                "explicitBounds": [0.1, 0.5, 1.0],
                                "bucketCounts": ["2", "5", "2", "1"],
                                "attributes": [{ "key": "route", "value": { "stringValue": "/pay" } }]
                            }]
                        }
                    },
                    {
                        "name": "queue_wait_seconds",
                        "exponentialHistogram": {
                            "dataPoints": [{
                                "timeUnixNano": "1700000010000000000",
                                "count": "25",
                                "sum": 12.5,
                                "positive": { "offset": 0, "bucketCounts": ["10", "15"] }
                            }]
                        }
                    }
                ]
            }]
        }]
    }))
    .unwrap();

    let metrics = parse_otlp_metrics_json(&payload).expect("parse OTLP JSON histograms");
    // Explicit histogram: 3 explicit bounds + +Inf + _count + _sum = 6
    // Exponential histogram: _count + _sum = 2
    assert_eq!(metrics.len(), 8);

    let buckets: BTreeMap<String, f64> = metrics
        .iter()
        .filter(|m| m.metric_name == "http_server_duration_bucket")
        .map(|m| (m.labels["le"].clone(), m.value))
        .collect();
    assert_eq!(buckets["0.1"], 2.0);
    assert_eq!(buckets["0.5"], 7.0);
    assert_eq!(buckets["1"], 9.0);
    assert_eq!(buckets["+Inf"], 10.0);

    assert!(metrics
        .iter()
        .any(|m| m.metric_name == "http_server_duration_count" && m.value == 10.0));
    assert!(metrics
        .iter()
        .any(|m| m.metric_name == "http_server_duration_sum" && (m.value - 4.25).abs() < 1e-9));
    assert!(metrics
        .iter()
        .any(|m| m.metric_name == "queue_wait_seconds_count" && m.value == 25.0));
    assert!(metrics
        .iter()
        .any(|m| m.metric_name == "queue_wait_seconds_sum" && (m.value - 12.5).abs() < 1e-9));
}

#[test]
fn sqlite_store_prunes_old_records_and_checkpoints_wal() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("telemetry.db");
    let store = TelemetryStore::open(&db_path).unwrap();

    let old_ts = rfc3339_secs(1_600_000_000);
    let now_secs = Utc::now().timestamp();
    let new_ts = rfc3339_secs(now_secs);

    store
        .insert_spans(&[
            SpanRecord {
                trace_id: "t-old".to_string(),
                span_id: "s-old".to_string(),
                service_name: "svc".to_string(),
                operation_name: "op".to_string(),
                http_route: None,
                status_code: 200,
                duration_ms: 5.0,
                is_error: false,
                attributes: BTreeMap::new(),
                recorded_at_utc: old_ts.clone(),
            },
            SpanRecord {
                trace_id: "t-new".to_string(),
                span_id: "s-new".to_string(),
                service_name: "svc".to_string(),
                operation_name: "op".to_string(),
                http_route: None,
                status_code: 200,
                duration_ms: 5.0,
                is_error: false,
                attributes: BTreeMap::new(),
                recorded_at_utc: new_ts.clone(),
            },
        ])
        .unwrap();
    store
        .insert_metrics(&[
            MetricPoint {
                service_name: "svc".to_string(),
                metric_name: "m".to_string(),
                labels: BTreeMap::new(),
                value: 1.0,
                recorded_at_utc: old_ts.clone(),
            },
            MetricPoint {
                service_name: "svc".to_string(),
                metric_name: "m".to_string(),
                labels: BTreeMap::new(),
                value: 2.0,
                recorded_at_utc: new_ts.clone(),
            },
        ])
        .unwrap();
    store
        .insert_logs(&[
            LogRecord {
                service_name: "svc".to_string(),
                severity_text: "INFO".to_string(),
                body: "old".to_string(),
                trace_id: None,
                attributes: BTreeMap::new(),
                recorded_at_utc: old_ts,
            },
            LogRecord {
                service_name: "svc".to_string(),
                severity_text: "INFO".to_string(),
                body: "new".to_string(),
                trace_id: None,
                attributes: BTreeMap::new(),
                recorded_at_utc: new_ts,
            },
        ])
        .unwrap();

    let summary = store.prune_before_epoch_ms(1_700_000_000_000).unwrap();
    assert_eq!(summary.spans_deleted, 1);
    assert_eq!(summary.metrics_deleted, 1);
    assert_eq!(summary.logs_deleted, 1);
    assert_eq!(store.list_spans("svc", 10).unwrap().len(), 1);
    assert_eq!(store.metric_series("svc", "m", 10).unwrap().len(), 1);
    assert_eq!(store.list_logs("svc", 10).unwrap().len(), 1);

    let (busy, _, _) = store.wal_checkpoint_truncate().unwrap();
    assert_eq!(busy, 0);

    // Also exercise `prune_and_checkpoint` with a long retention window (deletes 0 fresh items)
    let noop = store
        .prune_and_checkpoint(Duration::from_secs(365 * 24 * 3600))
        .unwrap();
    assert_eq!(noop.spans_deleted, 0);
}

// ===========================================================================
// 3. ClickHouse URL Validation, Redirect Policy, Error Cap, Async Insert, & Skip-SQLite
// ===========================================================================

#[test]
fn clickhouse_endpoint_validation_enforces_https_and_rejects_query_fragment() {
    assert!(validate_clickhouse_endpoint("https://ch.prod.example.com:8443").is_ok());
    assert!(validate_clickhouse_endpoint("http://127.0.0.1:8123").is_ok());
    assert!(validate_clickhouse_endpoint("http://localhost:8123").is_ok());
    assert!(validate_clickhouse_endpoint("http://[::1]:8123").is_ok());

    assert!(validate_clickhouse_endpoint("http://ch.prod.example.com:8123").is_err());
    assert!(validate_clickhouse_endpoint("https://localhost:8443?database=evil").is_err());
    assert!(validate_clickhouse_endpoint("https://localhost:8443#frag").is_err());
    assert!(validate_clickhouse_endpoint("https://user:pass@localhost:8443").is_err());
    assert!(validate_clickhouse_endpoint("ftp://localhost:8123").is_err());
}

#[tokio::test]
async fn clickhouse_disables_redirects_caps_errors_supports_async_insert_and_skip_sqlite() {
    let observed_queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let mode: Arc<Mutex<&'static str>> = Arc::new(Mutex::new("ok"));
    let redirect_hits: Arc<Mutex<usize>> = Arc::new(Mutex::new(0));

    // Secondary server to verify redirects are NEVER followed
    let redir_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redir_addr = redir_listener.local_addr().unwrap();
    let redir_hits_clone = Arc::clone(&redirect_hits);
    let redir_task = tokio::spawn(async move {
        if let Ok((stream, _)) = redir_listener.accept().await {
            *redir_hits_clone.lock().unwrap() += 1;
            let io = TokioIo::new(stream);
            let _ = http1::Builder::new()
                .serve_connection(
                    io,
                    service_fn(|_req: Request<Incoming>| async {
                        Ok::<_, Infallible>(Response::new(Full::new(Bytes::new())))
                    }),
                )
                .await;
        }
    });

    // Primary mock ClickHouse HTTP server on loopback
    let ch_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ch_addr = ch_listener.local_addr().unwrap();
    let q_log = Arc::clone(&observed_queries);
    let mode_clone = Arc::clone(&mode);
    let ch_task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = ch_listener.accept().await else {
                break;
            };
            let q_log = Arc::clone(&q_log);
            let mode_clone = Arc::clone(&mode_clone);
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let svc = service_fn(move |req: Request<Incoming>| {
                    let q_log = Arc::clone(&q_log);
                    let mode_clone = Arc::clone(&mode_clone);
                    async move {
                        let query = req.uri().query().unwrap_or("").to_string();
                        q_log.lock().unwrap().push(query);
                        let _ = req.into_body().collect().await;
                        let cur_mode = *mode_clone.lock().unwrap();
                        let resp = match cur_mode {
                            "redirect" => Response::builder()
                                .status(StatusCode::FOUND)
                                .header("location", format!("http://{redir_addr}/steal"))
                                .body(Full::new(Bytes::from_static(b"redirecting")))
                                .unwrap(),
                            "huge_error" => Response::builder()
                                .status(StatusCode::INTERNAL_SERVER_ERROR)
                                .body(Full::new(Bytes::from(vec![b'E'; 200_000])))
                                .unwrap(),
                            _ => Response::builder()
                                .status(StatusCode::OK)
                                .body(Full::new(Bytes::new()))
                                .unwrap(),
                        };
                        Ok::<_, Infallible>(resp)
                    }
                });
                let _ = http1::Builder::new().serve_connection(io, svc).await;
            });
        }
    });

    let cfg = ClickHouseConfig::new(format!("http://{ch_addr}"), "prod_db")
        .with_auth("writer", "secret-key")
        .with_async_insert(true);
    let client = Arc::new(ClickHouseClient::new(cfg).unwrap());

    // 1. async_insert=1 sent on insert_spans, and skip_sqlite_when_clickhouse skips SQLite
    let store = Arc::new(TelemetryStore::open_in_memory().unwrap());
    let gw = Arc::new(
        TelemetryGatewayServer::new(Arc::clone(&store))
            .with_clickhouse_client(Arc::clone(&client))
            .with_skip_sqlite_when_clickhouse(true),
    );
    let gw_handle = gw
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let span_resp = send_http_request(
        gw_handle.local_addr(),
        Method::POST,
        "/v1/traces",
        &[("content-type", "application/json")],
        serde_json::to_vec(&json!({
            "spans": [{
                "trace_id": "tr-1",
                "span_id": "sp-1",
                "service_name": "ch-only-svc",
                "operation_name": "GET /",
                "duration_ms": 5.0
            }]
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(span_resp.status, 200);
    assert!(
        store.list_spans("ch-only-svc", 10).unwrap().is_empty(),
        "skip_sqlite_when_clickhouse must avoid writing spans into SQLite"
    );
    {
        let qs = observed_queries.lock().unwrap();
        assert!(qs
            .iter()
            .any(|q| q.contains("database=prod_db") && q.contains("async_insert=1")));
    }

    // 2. Redirect must NOT be followed
    *mode.lock().unwrap() = "redirect";
    let redir_err = client
        .ensure_schema()
        .await
        .expect_err("302 redirect must not be followed");
    assert!(redir_err.to_string().contains("302"));
    assert_eq!(*redirect_hits.lock().unwrap(), 0);

    // 3. Oversized error body is capped at 64 KiB
    *mode.lock().unwrap() = "huge_error";
    let huge_err = client
        .ensure_schema()
        .await
        .expect_err("500 error must fail");
    let err_str = huge_err.to_string();
    assert!(err_str.contains("(truncated)"));
    assert!(err_str.len() < 70_000);

    gw_handle.shutdown().await;
    ch_task.abort();
    redir_task.abort();
}

// ===========================================================================
// 4. AWS Emulator Security & Correctness Regression Tests
// ===========================================================================

#[tokio::test]
async fn aws_emulator_dynamodb_condition_expression_s3_plus_sts_and_kms_hardening() {
    let aws = Arc::new(AwsEmulatorServer::new());
    let handle = aws
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let addr = handle.local_addr();

    // --- A. DynamoDB ConditionExpression (OpenTofu/Terraform state locking + unsupported syntax) ---
    let create_tbl = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("x-amz-target", "DynamoDB_20120810.CreateTable"),
            ("content-type", "application/x-amz-json-1.0"),
        ],
        serde_json::to_vec(&json!({
            "TableName": "tf-locks",
            "KeySchema": [{ "AttributeName": "LockID", "KeyType": "HASH" }]
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(create_tbl.status, 200);

    // First lock acquisition succeeds
    let lock1 = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("x-amz-target", "DynamoDB_20120810.PutItem"),
            ("content-type", "application/x-amz-json-1.0"),
        ],
        serde_json::to_vec(&json!({
            "TableName": "tf-locks",
            "Item": {
                "LockID": { "S": "prod/terraform.tfstate" },
                "Owner": { "S": "runner-1" }
            },
            "ConditionExpression": "attribute_not_exists(LockID)"
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(lock1.status, 200);

    // Second concurrent lock acquisition MUST fail with ConditionalCheckFailedException (HTTP 400)
    let lock2 = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("x-amz-target", "DynamoDB_20120810.PutItem"),
            ("content-type", "application/x-amz-json-1.0"),
        ],
        serde_json::to_vec(&json!({
            "TableName": "tf-locks",
            "Item": {
                "LockID": { "S": "prod/terraform.tfstate" },
                "Owner": { "S": "runner-2" }
            },
            "ConditionExpression": "attribute_not_exists(LockID)"
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(lock2.status, 400);
    let lock2_json: Value = serde_json::from_slice(&lock2.body).unwrap();
    assert!(lock2_json["__type"]
        .as_str()
        .unwrap()
        .contains("ConditionalCheckFailedException"));

    // UpdateItem with boolean combinators + ExpressionAttributeNames/Values
    let upd_ok = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("x-amz-target", "DynamoDB_20120810.UpdateItem"),
            ("content-type", "application/x-amz-json-1.0"),
        ],
        serde_json::to_vec(&json!({
            "TableName": "tf-locks",
            "Key": { "LockID": { "S": "prod/terraform.tfstate" } },
            "UpdateExpression": "SET #own = :new_owner",
            "ConditionExpression": "attribute_exists(#id) AND (#own = :old_owner OR NOT (#own <> :old_owner))",
            "ExpressionAttributeNames": { "#id": "LockID", "#own": "Owner" },
            "ExpressionAttributeValues": {
                ":old_owner": { "S": "runner-1" },
                ":new_owner": { "S": "runner-1-renewed" }
            },
            "ReturnValues": "ALL_NEW"
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(upd_ok.status, 200);
    let upd_json: Value = serde_json::from_slice(&upd_ok.body).unwrap();
    assert_eq!(upd_json["Attributes"]["Owner"]["S"], "runner-1-renewed");

    // DeleteItem with wrong owner fails with ConditionalCheckFailedException
    let del_fail = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("x-amz-target", "DynamoDB_20120810.DeleteItem"),
            ("content-type", "application/x-amz-json-1.0"),
        ],
        serde_json::to_vec(&json!({
            "TableName": "tf-locks",
            "Key": { "LockID": { "S": "prod/terraform.tfstate" } },
            "ConditionExpression": "Owner = :who",
            "ExpressionAttributeValues": { ":who": { "S": "wrong-runner" } }
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(del_fail.status, 400);
    assert!(std::str::from_utf8(&del_fail.body)
        .unwrap()
        .contains("ConditionalCheckFailedException"));

    // Unsupported ConditionExpression syntax MUST return HTTP 400 ValidationException
    let unsup = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("x-amz-target", "DynamoDB_20120810.PutItem"),
            ("content-type", "application/x-amz-json-1.0"),
        ],
        serde_json::to_vec(&json!({
            "TableName": "tf-locks",
            "Item": { "LockID": { "S": "other" } },
            "ConditionExpression": "begins_with(LockID, :p)",
            "ExpressionAttributeValues": { ":p": { "S": "prod" } }
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(unsup.status, 400);
    assert!(std::str::from_utf8(&unsup.body)
        .unwrap()
        .contains("ValidationException"));

    // --- B. S3 URL path decoding preserves literal `+` in object keys ---
    let mk_bkt = send_http_request(addr, Method::PUT, "/artifacts", &[], Bytes::new()).await;
    assert_eq!(mk_bkt.status, 200);
    let put_plus = send_http_request(
        addr,
        Method::PUT,
        "/artifacts/releases/foo+bar.txt",
        &[],
        "plus-payload",
    )
    .await;
    assert_eq!(put_plus.status, 200);

    // Must NOT be stored under `releases/foo bar.txt`
    let get_space = send_http_request(
        addr,
        Method::GET,
        "/artifacts/releases/foo%20bar.txt",
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(get_space.status, 404);

    // Must be retrievable via literal `+` and `%2B`, and listed with exact `+` key
    let get_plus = send_http_request(
        addr,
        Method::GET,
        "/artifacts/releases/foo+bar.txt",
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(get_plus.status, 200);
    assert_eq!(get_plus.body.as_ref(), b"plus-payload");

    let list_xml = send_http_request(
        addr,
        Method::GET,
        "/artifacts?list-type=2",
        &[],
        Bytes::new(),
    )
    .await;
    assert!(std::str::from_utf8(&list_xml.body)
        .unwrap()
        .contains("<Key>releases/foo+bar.txt</Key>"));

    // --- C. STS AssumeRoleWithWebIdentity JWT/ARN validation & OsRng credentials ---
    let valid_jwt = format!(
        "{}.{}.c2lnbmF0dXJl",
        URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#),
        URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&json!({
                "sub": "repo:acme/app:ref:refs/heads/main",
                "iss": "https://token.actions.githubusercontent.com",
                "exp": Utc::now().timestamp() + 3600
            }))
            .unwrap()
        )
    );
    let sts_call = |role_arn: &str, token: &str| {
        send_http_request(
            addr,
            Method::POST,
            "/",
            &[("content-type", "application/x-www-form-urlencoded")],
            format!(
                "Action=AssumeRoleWithWebIdentity&RoleArn={role_arn}&RoleSessionName=s1&WebIdentityToken={token}"
            ),
        )
    };
    let ok1 = sts_call("arn:aws:iam::000000000000:role/deploy-role", &valid_jwt).await;
    let ok2 = sts_call("arn:aws:iam::000000000000:role/deploy-role", &valid_jwt).await;
    assert_eq!(ok1.status, 200);
    assert_eq!(ok2.status, 200);
    // OsRng ensures distinct credentials across identical calls
    assert_ne!(ok1.body, ok2.body);

    // Invalid RoleArn rejected
    let bad_arn = sts_call("not-a-valid-arn", &valid_jwt).await;
    assert_eq!(bad_arn.status, 400);
    assert!(std::str::from_utf8(&bad_arn.body)
        .unwrap()
        .contains("ValidationError"));

    // Malformed JWT (not 3 segments) rejected
    let bad_jwt = sts_call(
        "arn:aws:iam::000000000000:role/deploy-role",
        "not.a.valid!jwt",
    )
    .await;
    assert_eq!(bad_jwt.status, 400);
    assert!(std::str::from_utf8(&bad_jwt.body)
        .unwrap()
        .contains("InvalidIdentityToken"));

    // Expired JWT rejected
    let expired_jwt = format!(
        "{}.{}.c2ln",
        URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256"}"#),
        URL_SAFE_NO_PAD.encode(br#"{"sub":"user","exp":1000}"#)
    );
    let exp_resp = sts_call("arn:aws:iam::000000000000:role/deploy-role", &expired_jwt).await;
    assert_eq!(exp_resp.status, 400);
    assert!(std::str::from_utf8(&exp_resp.body)
        .unwrap()
        .contains("ExpiredTokenException"));

    // --- D. KMS DescribeKey disabled state & 4 KiB Encrypt plaintext limit ---
    let create_key = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("x-amz-target", "TrentService.CreateKey"),
            ("content-type", "application/x-amz-json-1.1"),
        ],
        b"{}".as_slice(),
    )
    .await;
    assert_eq!(create_key.status, 200);
    let key_id = serde_json::from_slice::<Value>(&create_key.body).unwrap()["KeyMetadata"]["KeyId"]
        .as_str()
        .unwrap()
        .to_string();

    // Encrypt 4096 bytes succeeds, 4097 bytes fails with ValidationException
    let enc_4096 = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("x-amz-target", "TrentService.Encrypt"),
            ("content-type", "application/x-amz-json-1.1"),
        ],
        serde_json::to_vec(&json!({
            "KeyId": key_id,
            "Plaintext": BASE64_STD.encode(vec![0x42u8; 4096])
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(enc_4096.status, 200);

    let enc_4097 = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("x-amz-target", "TrentService.Encrypt"),
            ("content-type", "application/x-amz-json-1.1"),
        ],
        serde_json::to_vec(&json!({
            "KeyId": key_id,
            "Plaintext": BASE64_STD.encode(vec![0x42u8; 4097])
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(enc_4097.status, 400);
    assert!(std::str::from_utf8(&enc_4097.body)
        .unwrap()
        .contains("ValidationException"));

    // DisableKey + DescribeKey returns KeyState == "Disabled" and Enabled == false
    let dis = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("x-amz-target", "TrentService.DisableKey"),
            ("content-type", "application/x-amz-json-1.1"),
        ],
        serde_json::to_vec(&json!({ "KeyId": key_id })).unwrap(),
    )
    .await;
    assert_eq!(dis.status, 200);

    let desc = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("x-amz-target", "TrentService.DescribeKey"),
            ("content-type", "application/x-amz-json-1.1"),
        ],
        serde_json::to_vec(&json!({ "KeyId": key_id })).unwrap(),
    )
    .await;
    assert_eq!(desc.status, 200);
    let desc_json: Value = serde_json::from_slice(&desc.body).unwrap();
    assert_eq!(desc_json["KeyMetadata"]["Enabled"], false);
    assert_eq!(desc_json["KeyMetadata"]["KeyState"], "Disabled");

    handle.shutdown().await;
}

#[cfg(unix)]
#[test]
fn aws_snapshot_manifest_has_0600_mode_and_rejects_leaf_and_ancestor_symlinks() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let dir = tempfile::tempdir().unwrap();
    let snap_dir = dir.path().join("snap");
    let aws = AwsEmulatorServer::new();
    aws.snapshot_to_dir(&snap_dir).unwrap();

    let manifest = snap_dir.join("s3_manifest.json");
    let mode = std::fs::metadata(&manifest).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o600,
        "s3_manifest.json must be written with 0o600 permissions, got {:o}",
        mode
    );

    // Leaf symlink rejected
    let evil_target = dir.path().join("evil.json");
    std::fs::write(&evil_target, b"{}").unwrap();
    let leaf_dir = dir.path().join("leaf_symlink_snap");
    std::fs::create_dir_all(&leaf_dir).unwrap();
    symlink(&evil_target, leaf_dir.join("s3_manifest.json")).unwrap();
    assert!(matches!(
        aws.snapshot_to_dir(&leaf_dir),
        Err(TelemetryError::UnsafePath { .. })
    ));
    assert!(matches!(
        aws.load_from_dir(&leaf_dir),
        Err(TelemetryError::UnsafePath { .. })
    ));

    // Ancestor symlink rejected
    let real_parent = dir.path().join("real_parent");
    std::fs::create_dir_all(&real_parent).unwrap();
    let link_parent = dir.path().join("link_parent");
    symlink(&real_parent, &link_parent).unwrap();
    let nested_under_symlink = link_parent.join("nested_snap");
    assert!(matches!(
        aws.snapshot_to_dir(&nested_under_symlink),
        Err(TelemetryError::UnsafePath { .. })
    ));
}

// ===========================================================================
// 5. Prometheus Scraper SSRF Protection & Localhost Compatibility
// ===========================================================================

#[tokio::test]
async fn prometheus_scraper_blocks_cloud_metadata_ssrf_and_allows_localhost() {
    let store = TelemetryStore::open_in_memory().unwrap();

    for blocked_url in [
        "http://169.254.169.254/latest/meta-data/",
        "http://169.254.170.2/v2/credentials",
        "http://[fd00:ec2::254]/latest/meta-data/",
        "http://[::ffff:169.254.169.254]/latest/meta-data/",
        "http://[fe80::1]/metrics",
        "http://100.100.100.200/latest/meta-data/",
        "http://metadata.google.internal/computeMetadata/v1/",
    ] {
        let err = scrape_prometheus_endpoint(blocked_url, "svc", &store)
            .await
            .expect_err(&format!("SSRF target `{blocked_url}` must be blocked"));
        assert!(
            matches!(err, TelemetryError::InvalidUri { .. }),
            "expected InvalidUri for `{blocked_url}`, got {err:?}"
        );
    }

    // Localhost test server continues to work cleanly
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            let io = TokioIo::new(stream);
            let _ = http1::Builder::new()
                .serve_connection(
                    io,
                    service_fn(|_req: Request<Incoming>| async {
                        Ok::<_, Infallible>(Response::new(Full::new(Bytes::from_static(
                            b"local_up{env=\"test\"} 1\n",
                        ))))
                    }),
                )
                .await;
        }
    });

    let scraped =
        scrape_prometheus_endpoint(&format!("http://{addr}/metrics"), "local-svc", &store)
            .await
            .expect("localhost scrape must succeed");
    assert_eq!(scraped, 1);
    srv.abort();
}
