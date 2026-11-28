//! End-to-end integration tests for `mf-telemetry`:
//! 1. Live `TelemetryGatewayServer` ingesting OTLP traces/metrics/logs + live Prometheus `/metrics`
//!    scraping + `/api/v1/query` SLO & metric evaluation + ClickHouse DDL export.
//! 2. Zero-config `generate_service_observability` (Perses dashboards + SLO alert rules) +
//!    `AlarmEngine` firing on 5xx spikes, CLI warning banner, on-call assignment, escalation,
//!    human acknowledgement, `alarm_to_incident_alert` conversion, and auto-resolution.
//! 3. Live `AwsEmulatorServer` round-tripping S3 `PUT/GET/HEAD/LIST/DELETE` + CoW-ready disk
//!    snapshot/restore, SQS (JSON `AmazonSQS.*` & Query/Form `Action=*` + FIFO dedup),
//!    DynamoDB (`CreateTable/PutItem/GetItem/DeleteItem/Scan`), and STS (`GetCallerIdentity` &
//!    `AssumeRoleWithWebIdentity`).

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use bytes::Bytes;
use chrono::DateTime;
use http::header::{CONNECTION, CONTENT_TYPE, HOST};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_protocol::{AlertSource, MakefastConfig, RiskLevel};
use mf_telemetry::{
    alarm_to_incident_alert, format_cli_alarm_banner, generate_service_observability,
    parse_prometheus_exposition, render_clickhouse_schema_sql, scrape_prometheus_endpoint,
    write_observability_bundle, AlarmEngine, AlarmState, AlarmStore, AwsEmulatorServer,
    OncallSchedule, PersesDashboardSpec, PrometheusValueKind, SloAlertRule, SpanRecord,
    TelemetryError, TelemetryGatewayServer, TelemetryQueryResponse, TelemetryStore,
};
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::net::{TcpListener, TcpStream};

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

#[tokio::test]
async fn telemetry_gateway_otlp_and_prometheus_scrape_end_to_end() {
    let tmp = tempdir().expect("tempdir");
    let db_path = tmp.path().join("telemetry.sqlite");
    let store = Arc::new(TelemetryStore::open(&db_path).expect("open WAL telemetry store"));
    assert_eq!(store.journal_mode().expect("journal mode"), "wal");

    let ch_sql = render_clickhouse_schema_sql();
    assert!(ch_sql.contains("CREATE TABLE IF NOT EXISTS otel_spans"));
    assert!(ch_sql.contains("CREATE TABLE IF NOT EXISTS otel_metrics"));
    assert!(ch_sql.contains("CREATE TABLE IF NOT EXISTS otel_logs"));
    assert!(ch_sql.contains("ENGINE = MergeTree"));

    // Start a live mock Prometheus exporter serving `/metrics` with `# HELP`, `# TYPE`,
    // histogram `+Inf` labels, escaped quotes, and non-finite `NaN`/`+Inf`/`-Inf` samples.
    let prom_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind prom exporter");
    let prom_addr = prom_listener.local_addr().expect("prom addr");
    let prom_task = tokio::spawn(async move {
        if let Ok((stream, _)) = prom_listener.accept().await {
            let io = TokioIo::new(stream);
            let svc = service_fn(|_req: Request<Incoming>| async move {
                let exposition = "\
# HELP checkout_queue_depth Current checkout worker queue depth
# TYPE checkout_queue_depth gauge
checkout_queue_depth{shard=\"us-east-1a\",note=\"fast \\\"lane\\\"\"} 17.5 1700000001000
checkout_queue_depth{shard=\"us-east-1b\"} 24.0 1700000002000
# HELP http_request_duration_seconds_bucket Histogram buckets
# TYPE http_request_duration_seconds_bucket counter
http_request_duration_seconds_bucket{le=\"+Inf\",route=\"/api/pay\"} 128
corrupted_sensor_reading NaN
saturation_ratio +Inf
underflow_offset -Inf
";
                Ok::<_, Infallible>(
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(CONTENT_TYPE, "text/plain; version=0.0.4")
                        .body(Full::new(Bytes::from_static(exposition.as_bytes())))
                        .unwrap(),
                )
            });
            let _ = http1::Builder::new().serve_connection(io, svc).await;
        }
    });

    // Start live TelemetryGatewayServer
    let gateway = Arc::new(TelemetryGatewayServer::new(Arc::clone(&store)));
    let gw_handle = gateway
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start telemetry gateway");
    let gw_addr = gw_handle.local_addr();

    // Liveness probe
    let health = send_http_request(gw_addr, Method::GET, "/healthz", &[], Bytes::new()).await;
    assert_eq!(health.status, 200);

    // 1. Ingest OTLP/JSON traces (8 healthy 200 spans + 2 failing 502 spans on `/api/pay`)
    let mut otlp_spans = Vec::new();
    for i in 0..10u64 {
        let is_fail = i >= 8;
        let duration_ns = if is_fail {
            420_000_000u64 // 420 ms
        } else {
            (20 + i * 5) * 1_000_000 // 20..=55 ms
        };
        let start_ns = 1_700_000_000_000_000_000u64 + i * 1_000_000_000;
        let end_ns = start_ns + duration_ns;
        otlp_spans.push(json!({
            "traceId": format!("000000000000000000000000000000{:02x}", i + 1),
            "spanId": format!("00000000000000{:02x}", i + 1),
            "name": "POST /api/pay",
            "startTimeUnixNano": start_ns.to_string(),
            "endTimeUnixNano": end_ns.to_string(),
            "status": { "code": if is_fail { 2 } else { 1 } },
            "attributes": [
                { "key": "http.route", "value": { "stringValue": "/api/pay" } },
                { "key": "http.response.status_code", "value": { "intValue": if is_fail { "502" } else { "200" } } }
            ]
        }));
    }
    let otlp_traces_payload = json!({
        "resourceSpans": [{
            "resource": {
                "attributes": [
                    { "key": "service.name", "value": { "stringValue": "checkout" } }
                ]
            },
            "scopeSpans": [{
                "spans": otlp_spans
            }]
        }]
    });

    let trace_resp = send_http_request(
        gw_addr,
        Method::POST,
        "/v1/traces",
        &[("content-type", "application/json")],
        serde_json::to_vec(&otlp_traces_payload).unwrap(),
    )
    .await;
    assert_eq!(trace_resp.status, 200);
    let trace_ack: Value = serde_json::from_slice(&trace_resp.body).unwrap();
    assert_eq!(trace_ack["ingested_spans"], 10);

    // 2. Ingest OTLP/JSON metrics (gauge + sum)
    let otlp_metrics_payload = json!({
        "resourceMetrics": [{
            "resource": {
                "attributes": [{ "key": "service.name", "value": { "stringValue": "checkout" } }]
            },
            "scopeMetrics": [{
                "metrics": [
                    {
                        "name": "db_pool_active_connections",
                        "gauge": {
                            "dataPoints": [{
                                "timeUnixNano": "1700000005000000000",
                                "asInt": "14",
                                "attributes": [{ "key": "pool", "value": { "stringValue": "primary" } }]
                            }]
                        }
                    },
                    {
                        "name": "payments_processed_total",
                        "sum": {
                            "dataPoints": [{
                                "timeUnixNano": "1700000006000000000",
                                "asDouble": 982.0
                            }]
                        }
                    }
                ]
            }]
        }]
    });
    let metrics_resp = send_http_request(
        gw_addr,
        Method::POST,
        "/v1/metrics",
        &[("content-type", "application/json")],
        serde_json::to_vec(&otlp_metrics_payload).unwrap(),
    )
    .await;
    assert_eq!(metrics_resp.status, 200);
    let metrics_ack: Value = serde_json::from_slice(&metrics_resp.body).unwrap();
    assert_eq!(metrics_ack["ingested_metrics"], 2);

    // 3. Ingest OTLP/JSON logs
    let otlp_logs_payload = json!({
        "resourceLogs": [{
            "resource": {
                "attributes": [{ "key": "service.name", "value": { "stringValue": "checkout" } }]
            },
            "scopeLogs": [{
                "logRecords": [{
                    "timeUnixNano": "1700000008000000000",
                    "severityText": "ERROR",
                    "body": { "stringValue": "upstream gateway timeout talking to stripe" },
                    "traceId": "00000000000000000000000000000009",
                    "attributes": [{ "key": "upstream", "value": { "stringValue": "stripe" } }]
                }]
            }]
        }]
    });
    let logs_resp = send_http_request(
        gw_addr,
        Method::POST,
        "/v1/logs",
        &[("content-type", "application/json")],
        serde_json::to_vec(&otlp_logs_payload).unwrap(),
    )
    .await;
    assert_eq!(logs_resp.status, 200);
    assert_eq!(store.list_logs("checkout", 10).unwrap().len(), 1);

    // 4. Scrape the live Prometheus `/metrics` endpoint + ingest direct Prometheus exposition
    let scraped_count =
        scrape_prometheus_endpoint(&format!("http://{prom_addr}/metrics"), "checkout", &store)
            .await
            .expect("scrape live Prometheus endpoint");
    assert_eq!(scraped_count, 3);
    let _ = prom_task.await;

    let push_prom_resp = send_http_request(
        gw_addr,
        Method::POST,
        "/v1/prometheus/ingest?service=checkout",
        &[("content-type", "text/plain")],
        "checkout_queue_depth{shard=\"us-east-1c\"} 31.25 1700000009000\n",
    )
    .await;
    assert_eq!(push_prom_resp.status, 200);

    // 5. Query `/api/v1/query?service=checkout&metric=checkout_queue_depth`
    let query_resp = send_http_request(
        gw_addr,
        Method::GET,
        "/api/v1/query?service=checkout&metric=checkout_queue_depth",
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(query_resp.status, 200);
    let parsed_query: TelemetryQueryResponse = serde_json::from_slice(&query_resp.body).unwrap();
    assert_eq!(parsed_query.service, "checkout");
    assert!(!parsed_query.ok); // 20% error rate > 5%
    assert_eq!(parsed_query.slo.total_spans, 10);
    assert_eq!(parsed_query.slo.error_spans, 2);
    assert!((parsed_query.slo.error_rate - 0.20).abs() < 1e-9);
    assert_eq!(
        parsed_query.slo.top_failing_route.as_deref(),
        Some("/api/pay")
    );
    assert!(parsed_query.slo.p99_ms >= 420.0);
    assert!(parsed_query.slo.p50_ms >= 35.0 && parsed_query.slo.p50_ms <= 45.0);
    assert_eq!(parsed_query.metrics.len(), 3);
    assert_eq!(parsed_query.latest_metric_value, Some(31.25));

    gw_handle.shutdown().await;
}

#[tokio::test]
async fn generated_perses_observability_and_alarms_escalation_pipeline() {
    let toml_raw = r#"
[project]
name = "commerce-core"
cloud = "aws"

[[services]]
name = "payments-api"
command = "./bin/payments"
port = 8080
"#;
    let config = MakefastConfig::from_toml_str(toml_raw).expect("parse makefast.toml");
    let bundle =
        generate_service_observability(&config, &["settlement-worker".to_string()], 0.99, 180.0);

    assert_eq!(
        bundle.services,
        vec!["payments-api".to_string(), "settlement-worker".to_string()]
    );
    assert_eq!(bundle.dashboards.len(), 2);
    assert_eq!(bundle.alert_rules.len(), 2);
    assert_eq!(bundle.files.len(), 4);

    // Verify Perses Dashboard JSON structure & required panels
    let payments_dash_file = bundle
        .files
        .iter()
        .find(|f| f.relative_path == "observability/dashboards/payments-api.perses.json")
        .expect("payments-api Perses dashboard file");
    let parsed_dash: PersesDashboardSpec =
        serde_json::from_str(&payments_dash_file.content).expect("valid PersesDashboardSpec JSON");
    assert_eq!(parsed_dash.kind, "Dashboard");
    for required_panel in [
        "request_rate",
        "error_rate_pct",
        "latency_percentiles",
        "db_and_outbound_spans",
        "active_alarms",
    ] {
        assert!(
            parsed_dash.spec.panels.contains_key(required_panel),
            "missing Perses panel `{required_panel}`"
        );
    }

    // Verify SloAlertRule file deserialization
    let payments_rule_file = bundle
        .files
        .iter()
        .find(|f| f.relative_path == "observability/alerts/payments-api-slo.json")
        .expect("payments-api SLO rule file");
    let parsed_rule: SloAlertRule =
        serde_json::from_str(&payments_rule_file.content).expect("valid SloAlertRule JSON");
    assert_eq!(parsed_rule.service, "payments-api");
    assert!((parsed_rule.max_error_rate - 0.01).abs() < 1e-6);
    assert!((parsed_rule.max_p99_ms - 180.0).abs() < 1e-6);

    // Write generated observability files safely to disk & verify overwrite protection
    let out_dir = tempdir().expect("tempdir");
    let written = write_observability_bundle(&bundle, out_dir.path(), false)
        .expect("write observability bundle");
    assert_eq!(written.len(), 4);
    assert!(matches!(
        write_observability_bundle(&bundle, out_dir.path(), false),
        Err(TelemetryError::FileAlreadyExists { .. })
    ));

    // Wire TelemetryStore + AlarmStore + OncallSchedule + AlarmEngine into TelemetryGatewayServer
    let telemetry_store = Arc::new(TelemetryStore::open_in_memory().unwrap());
    let alarm_db_path = out_dir.path().join("alarms.sqlite");
    let alarm_store = Arc::new(AlarmStore::open(&alarm_db_path).expect("open WAL alarm store"));
    assert_eq!(alarm_store.journal_mode().unwrap(), "wal");

    alarm_store
        .upsert_schedule(&OncallSchedule {
            schedule_id: "sched-payments".to_string(),
            service: "payments-api".to_string(),
            primary_actor: "alice@makefast.dev".to_string(),
            secondary_actor: "bob@makefast.dev".to_string(),
            escalate_after_secs: 300,
        })
        .expect("upsert schedule");

    let alarm_engine = Arc::new(AlarmEngine::with_rules(
        Arc::clone(&alarm_store),
        bundle.alert_rules.clone(),
    ));
    let gateway = Arc::new(TelemetryGatewayServer::with_alarm_engine(
        Arc::clone(&telemetry_store),
        Arc::clone(&alarm_engine),
    ));
    let gw_handle = gateway
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start gateway with alarm engine");

    // Send a simplified `Vec<SpanRecord>` batch with a 5xx spike on `/v1/charge`
    let mut spike_spans = Vec::new();
    for idx in 0..8 {
        let failing = idx < 3; // 3/8 = 37.5% 5xx > 1% budget
        spike_spans.push(SpanRecord {
            trace_id: format!("trace-spike-{idx}"),
            span_id: format!("span-spike-{idx}"),
            service_name: "payments-api".to_string(),
            operation_name: "POST /v1/charge".to_string(),
            http_route: Some("/v1/charge".to_string()),
            status_code: if failing { 503 } else { 200 },
            duration_ms: if failing { 310.0 } else { 25.0 },
            is_error: failing,
            attributes: BTreeMap::new(),
            recorded_at_utc: "2026-11-28T02:00:00Z".to_string(),
        });
    }

    let ingest_resp = send_http_request(
        gw_handle.local_addr(),
        Method::POST,
        "/v1/traces",
        &[("content-type", "application/json")],
        serde_json::to_vec(&spike_spans).unwrap(),
    )
    .await;
    assert_eq!(ingest_resp.status, 200);
    let ingest_body: Value = serde_json::from_slice(&ingest_resp.body).unwrap();
    assert_eq!(ingest_body["active_alarms"], 1);

    // Re-evaluating idempotently keeps the exact same single firing alarm
    let active = alarm_engine
        .evaluate_service_rules(&telemetry_store, &bundle.alert_rules)
        .expect("idempotent evaluation");
    assert_eq!(active.len(), 1);
    let firing_alarm = &active[0];
    assert_eq!(firing_alarm.state, AlarmState::Firing);
    assert_eq!(firing_alarm.service, "payments-api");
    assert_eq!(
        firing_alarm.assigned_oncall.as_deref(),
        Some("alice@makefast.dev")
    );
    assert_eq!(firing_alarm.escalation_level, 0);
    assert_eq!(firing_alarm.failing_route.as_deref(), Some("/v1/charge"));
    assert_eq!(firing_alarm.severity, RiskLevel::High);

    // Verify CLI warning banner renders while Firing
    let banner = format_cli_alarm_banner(&active).expect("banner must render when Firing");
    assert!(banner.contains("WARNING: 1 active Makefast alarm(s) firing"));
    assert!(banner.contains("payments-api"));
    assert!(banner.contains("/v1/charge"));
    assert!(banner.contains("alice@makefast.dev"));

    // Escalate after 305 seconds unacknowledged -> switches to secondary on-call (`bob@makefast.dev`)
    let triggered_epoch = DateTime::parse_from_rfc3339(&firing_alarm.triggered_at_utc)
        .unwrap()
        .timestamp();
    let escalated = alarm_engine
        .escalate_unacknowledged(triggered_epoch + 305)
        .expect("escalate unacknowledged");
    assert_eq!(escalated.len(), 1);
    assert_eq!(escalated[0].escalation_level, 1);
    assert_eq!(
        escalated[0].assigned_oncall.as_deref(),
        Some("bob@makefast.dev")
    );

    // Human acknowledgement silences the CLI firing banner while keeping alarm record intact
    let acked = alarm_engine
        .acknowledge_alarm(&firing_alarm.alarm_id, "bob@makefast.dev")
        .expect("acknowledge alarm");
    assert_eq!(acked.state, AlarmState::Acknowledged);
    assert_eq!(acked.acknowledged_by.as_deref(), Some("bob@makefast.dev"));
    assert!(acked.acknowledged_at_utc.is_some());
    assert!(format_cli_alarm_banner(std::slice::from_ref(&acked)).is_none());

    // Bridge to `mf_protocol::IncidentAlert` for `mf-incident` deterministic fork reproduction
    let incident_alert = alarm_to_incident_alert(firing_alarm);
    assert_eq!(incident_alert.incident_id, firing_alarm.alarm_id);
    assert_eq!(incident_alert.source, AlertSource::OpenTelemetry);
    assert_eq!(incident_alert.service, "payments-api");
    assert_eq!(incident_alert.failing_route.as_deref(), Some("/v1/charge"));
    assert_eq!(incident_alert.error_rate_pct, Some(37.5));
    assert_eq!(
        incident_alert.metadata.get("rule_id").map(String::as_str),
        Some("payments-api-slo-burn")
    );

    gw_handle.shutdown().await;
}

#[tokio::test]
async fn aws_emulator_s3_snapshot_sqs_dynamodb_and_sts_end_to_end() {
    let emulator = Arc::new(AwsEmulatorServer::new());
    let handle = emulator
        .clone()
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start AWS emulator");
    let addr = handle.local_addr();
    let aws_env = handle.aws_env();
    assert_eq!(
        aws_env.get("AWS_ENDPOINT_URL").map(String::as_str),
        Some(handle.base_url().as_str())
    );

    // -----------------------------------------------------------------------
    // 1. S3: CreateBucket, PutObject, HeadObject, GetObject, ListObjectsV2,
    //        snapshot_to_dir, DeleteObject, and CoW-ready restore via load_from_dir
    // -----------------------------------------------------------------------
    let create_bucket =
        send_http_request(addr, Method::PUT, "/replay-corpora", &[], Bytes::new()).await;
    assert_eq!(create_bucket.status, 200);

    let payload_a = Bytes::from_static(b"\x00\x01\x02makefast-binary-snapshot-payload");
    let put_a = send_http_request(
        addr,
        Method::PUT,
        "/replay-corpora/2026/11/session-01.bin",
        &[("content-type", "application/octet-stream")],
        payload_a.clone(),
    )
    .await;
    assert_eq!(put_a.status, 200);
    let etag_a = put_a.headers.get("etag").expect("S3 ETag header").clone();
    assert!(etag_a.starts_with('"') && etag_a.ends_with('"') && etag_a.len() == 34);

    let put_b = send_http_request(
        addr,
        Method::PUT,
        "/replay-corpora/2026/11/metadata.json",
        &[("content-type", "application/json")],
        r#"{"exchanges":42}"#,
    )
    .await;
    assert_eq!(put_b.status, 200);

    let head_a = send_http_request(
        addr,
        Method::HEAD,
        "/replay-corpora/2026/11/session-01.bin",
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(head_a.status, 200);
    assert_eq!(
        head_a.headers.get("content-length").map(String::as_str),
        Some(payload_a.len().to_string().as_str())
    );

    let get_a = send_http_request(
        addr,
        Method::GET,
        "/replay-corpora/2026/11/session-01.bin",
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(get_a.status, 200);
    assert_eq!(get_a.body, payload_a);
    assert_eq!(
        get_a.headers.get("content-type").map(String::as_str),
        Some("application/octet-stream")
    );

    let list_res = send_http_request(
        addr,
        Method::GET,
        "/replay-corpora?list-type=2&prefix=2026/11/",
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(list_res.status, 200);
    let list_xml = std::str::from_utf8(&list_res.body).unwrap();
    assert!(list_xml.contains("<ListBucketResult"));
    assert!(list_xml.contains("<KeyCount>2</KeyCount>"));
    assert!(list_xml.contains("<Key>2026/11/metadata.json</Key>"));
    assert!(list_xml.contains("<Key>2026/11/session-01.bin</Key>"));

    // Snapshot S3 state to disk, delete object in live emulator, then restore into forked emulator
    let snap_dir = tempdir().expect("snapshot dir");
    emulator
        .snapshot_to_dir(snap_dir.path())
        .expect("snapshot S3 state to disk");

    let del_a = send_http_request(
        addr,
        Method::DELETE,
        "/replay-corpora/2026/11/session-01.bin",
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(del_a.status, 204);
    let missing_after_del = send_http_request(
        addr,
        Method::GET,
        "/replay-corpora/2026/11/session-01.bin",
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(missing_after_del.status, 404);

    let forked_emulator =
        Arc::new(AwsEmulatorServer::open_from_dir(snap_dir.path()).expect("restore from snapshot"));
    let forked_handle = forked_emulator
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start restored emulator");
    let restored_get = send_http_request(
        forked_handle.local_addr(),
        Method::GET,
        "/replay-corpora/2026/11/session-01.bin",
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(restored_get.status, 200);
    assert_eq!(restored_get.body, payload_a);
    forked_handle.shutdown().await;

    // -----------------------------------------------------------------------
    // 2. SQS: JSON `X-Amz-Target: AmazonSQS.*` AND Query/Form `Action=*`
    // -----------------------------------------------------------------------
    let sqs_create = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", "AmazonSQS.CreateQueue"),
        ],
        serde_json::to_vec(&json!({
            "QueueName": "orders.fifo",
            "Attributes": {
                "FifoQueue": "true",
                "ContentBasedDeduplication": "true"
            }
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(sqs_create.status, 200);
    let queue_url = serde_json::from_slice::<Value>(&sqs_create.body).unwrap()["QueueUrl"]
        .as_str()
        .unwrap()
        .to_string();

    // Send duplicate FIFO messages -> deduplicated to 1 queued entry
    for _ in 0..2 {
        let send_res = send_http_request(
            addr,
            Method::POST,
            "/",
            &[
                ("content-type", "application/x-amz-json-1.0"),
                ("x-amz-target", "AmazonSQS.SendMessage"),
            ],
            serde_json::to_vec(&json!({
                "QueueUrl": queue_url,
                "MessageBody": "{\"order_id\":\"ord-1001\"}",
                "MessageGroupId": "tenant-a"
            }))
            .unwrap(),
        )
        .await;
        assert_eq!(send_res.status, 200);
    }

    let recv_res = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", "AmazonSQS.ReceiveMessage"),
        ],
        serde_json::to_vec(&json!({
            "QueueUrl": queue_url,
            "MaxNumberOfMessages": 5,
            "VisibilityTimeout": 30
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(recv_res.status, 200);
    let recv_json: Value = serde_json::from_slice(&recv_res.body).unwrap();
    let msgs = recv_json["Messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0]["Body"], "{\"order_id\":\"ord-1001\"}");
    let receipt_handle = msgs[0]["ReceiptHandle"].as_str().unwrap().to_string();

    let del_msg = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", "AmazonSQS.DeleteMessage"),
        ],
        serde_json::to_vec(&json!({
            "QueueUrl": queue_url,
            "ReceiptHandle": receipt_handle,
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(del_msg.status, 200);

    // Also exercise SQS Query/Form protocol (`Action=CreateQueue|SendMessage|ReceiveMessage|DeleteMessage`)
    let form_create = send_http_request(
        addr,
        Method::POST,
        "/",
        &[("content-type", "application/x-www-form-urlencoded")],
        "Action=CreateQueue&QueueName=webhooks-standard",
    )
    .await;
    assert_eq!(form_create.status, 200);
    assert!(std::str::from_utf8(&form_create.body)
        .unwrap()
        .contains("<CreateQueueResponse"));

    let form_send = send_http_request(
        addr,
        Method::POST,
        "/000000000000/webhooks-standard",
        &[("content-type", "application/x-www-form-urlencoded")],
        "Action=SendMessage&MessageBody=ping-from-form",
    )
    .await;
    assert_eq!(form_send.status, 200);

    let form_recv = send_http_request(
        addr,
        Method::POST,
        "/000000000000/webhooks-standard",
        &[("content-type", "application/x-www-form-urlencoded")],
        "Action=ReceiveMessage&MaxNumberOfMessages=1",
    )
    .await;
    assert_eq!(form_recv.status, 200);
    let form_recv_xml = std::str::from_utf8(&form_recv.body).unwrap();
    assert!(form_recv_xml.contains("<Body>ping-from-form</Body>"));
    let rh_start = form_recv_xml.find("<ReceiptHandle>").unwrap() + "<ReceiptHandle>".len();
    let rh_end = form_recv_xml.find("</ReceiptHandle>").unwrap();
    let form_rh = &form_recv_xml[rh_start..rh_end];

    let form_del = send_http_request(
        addr,
        Method::POST,
        "/000000000000/webhooks-standard",
        &[("content-type", "application/x-www-form-urlencoded")],
        format!("Action=DeleteMessage&ReceiptHandle={form_rh}"),
    )
    .await;
    assert_eq!(form_del.status, 200);

    // -----------------------------------------------------------------------
    // 3. DynamoDB: CreateTable, PutItem, GetItem, Scan, DeleteItem
    // -----------------------------------------------------------------------
    let ddb_create = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", "DynamoDB_20120810.CreateTable"),
        ],
        serde_json::to_vec(&json!({
            "TableName": "IdempotencyLocks",
            "KeySchema": [
                { "AttributeName": "pk", "KeyType": "HASH" },
                { "AttributeName": "sk", "KeyType": "RANGE" }
            ],
            "AttributeDefinitions": [
                { "AttributeName": "pk", "AttributeType": "S" },
                { "AttributeName": "sk", "AttributeType": "S" }
            ]
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(ddb_create.status, 200);

    for (sk, state_str) in [("step#1", "COMMITTED"), ("step#2", "IN_PROGRESS")] {
        let put_item = send_http_request(
            addr,
            Method::POST,
            "/",
            &[
                ("content-type", "application/x-amz-json-1.0"),
                ("x-amz-target", "DynamoDB_20120810.PutItem"),
            ],
            serde_json::to_vec(&json!({
                "TableName": "IdempotencyLocks",
                "Item": {
                    "pk": { "S": "tenant#42" },
                    "sk": { "S": sk },
                    "status": { "S": state_str }
                }
            }))
            .unwrap(),
        )
        .await;
        assert_eq!(put_item.status, 200);
    }

    let get_item = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", "DynamoDB_20120810.GetItem"),
        ],
        serde_json::to_vec(&json!({
            "TableName": "IdempotencyLocks",
            "Key": {
                "pk": { "S": "tenant#42" },
                "sk": { "S": "step#1" }
            }
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(get_item.status, 200);
    let got_json: Value = serde_json::from_slice(&get_item.body).unwrap();
    assert_eq!(got_json["Item"]["status"]["S"], "COMMITTED");

    let scan_res = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", "DynamoDB_20120810.Scan"),
        ],
        serde_json::to_vec(&json!({ "TableName": "IdempotencyLocks" })).unwrap(),
    )
    .await;
    assert_eq!(scan_res.status, 200);
    let scan_json: Value = serde_json::from_slice(&scan_res.body).unwrap();
    assert_eq!(scan_json["Count"], 2);

    let del_item = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", "DynamoDB_20120810.DeleteItem"),
        ],
        serde_json::to_vec(&json!({
            "TableName": "IdempotencyLocks",
            "Key": {
                "pk": { "S": "tenant#42" },
                "sk": { "S": "step#1" }
            }
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(del_item.status, 200);

    let get_deleted = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", "DynamoDB_20120810.GetItem"),
        ],
        serde_json::to_vec(&json!({
            "TableName": "IdempotencyLocks",
            "Key": {
                "pk": { "S": "tenant#42" },
                "sk": { "S": "step#1" }
            }
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(get_deleted.status, 200);
    assert!(serde_json::from_slice::<Value>(&get_deleted.body).unwrap()["Item"].is_null());

    // -----------------------------------------------------------------------
    // 4. STS: GetCallerIdentity & AssumeRoleWithWebIdentity
    // -----------------------------------------------------------------------
    let caller_id = send_http_request(
        addr,
        Method::POST,
        "/",
        &[("content-type", "application/x-www-form-urlencoded")],
        "Action=GetCallerIdentity&Version=2011-06-15",
    )
    .await;
    assert_eq!(caller_id.status, 200);
    let caller_xml = std::str::from_utf8(&caller_id.body).unwrap();
    assert!(caller_xml.contains("arn:aws:sts::000000000000:assumed-role/makefast-local/"));

    let fake_jwt = format!(
        "{}.{}.sig",
        URL_SAFE_NO_PAD.encode(br#"{"alg":"EdDSA"}"#),
        URL_SAFE_NO_PAD.encode(br#"{"sub":"repo:acme/payments:ref:refs/heads/main"}"#)
    );
    let assume_web = send_http_request(
        addr,
        Method::POST,
        "/",
        &[("content-type", "application/x-www-form-urlencoded")],
        format!(
            "Action=AssumeRoleWithWebIdentity&RoleArn=arn:aws:iam::000000000000:role/makefast-local&RoleSessionName=ci-fork-1&WebIdentityToken={fake_jwt}"
        ),
    )
    .await;
    assert_eq!(assume_web.status, 200);
    let assume_xml = std::str::from_utf8(&assume_web.body).unwrap();
    assert!(assume_xml
        .contains("<Arn>arn:aws:sts::000000000000:assumed-role/makefast-local/ci-fork-1</Arn>"));
    assert!(assume_xml.contains("<AccessKeyId>ASIA"));
    assert!(assume_xml.contains("<SecretAccessKey>"));
    assert!(assume_xml.contains("<SessionToken>"));
    assert!(assume_xml
        .contains("<SubjectFromWebIdentityToken>repo:acme/payments:ref:refs/heads/main</SubjectFromWebIdentityToken>"));

    handle.shutdown().await;
}

#[test]
fn prometheus_parser_edge_cases_and_fallback_service_observability() {
    let raw = r#"
# HELP api_requests_total Requests with escaped commas, quotes, and newlines
# TYPE api_requests_total counter
api_requests_total{route="/v1/a,b",detail="line1\n\"quoted\"\\slash",} 99.5 1700000100.250
metric_nan NaN
metric_pos_inf +Inf
metric_neg_inf -Inf
# EOF
ignored_after_eof 123
"#;
    let expo = parse_prometheus_exposition(raw, "edge-gateway").expect("parse exposition");
    assert_eq!(
        expo.type_by_metric
            .get("api_requests_total")
            .map(String::as_str),
        Some("counter")
    );
    assert_eq!(expo.raw_samples.len(), 4);
    assert_eq!(expo.finite_points.len(), 1);
    assert_eq!(expo.non_finite_skipped, 3);
    assert_eq!(expo.raw_samples[1].value, PrometheusValueKind::NaN);
    assert_eq!(expo.raw_samples[2].value, PrometheusValueKind::PosInf);
    assert_eq!(expo.raw_samples[3].value, PrometheusValueKind::NegInf);

    let pt = &expo.finite_points[0];
    assert_eq!(pt.service_name, "edge-gateway");
    assert_eq!(pt.labels.get("route").map(String::as_str), Some("/v1/a,b"));
    assert_eq!(
        pt.labels.get("detail").map(String::as_str),
        Some("line1\n\"quoted\"\\slash")
    );

    // Fallback to `config.project.name` when `services` and `discovered_services` are empty
    let min_cfg = MakefastConfig::from_toml_str("[project]\nname = \"solo-monolith\"\n").unwrap();
    let bundle = generate_service_observability(&min_cfg, &[], 99.9, 120.0);
    assert_eq!(bundle.services, vec!["solo-monolith".to_string()]);
    assert_eq!(bundle.alert_rules[0].severity, RiskLevel::Critical);
    assert!((bundle.alert_rules[0].max_error_rate - 0.001).abs() < 1e-6);
}

#[tokio::test]
async fn alarm_auto_resolves_on_recovery_and_sqs_visibility_timeout_hides_inflight() {
    // 1. Verify alarm auto-resolution when subsequent window returns inside SLO budget
    let telemetry_store = TelemetryStore::open_in_memory().unwrap();
    let alarm_store = Arc::new(AlarmStore::open_in_memory().unwrap());
    let engine = AlarmEngine::new(Arc::clone(&alarm_store));
    let rules = vec![SloAlertRule {
        rule_id: "orders-slo".to_string(),
        service: "orders".to_string(),
        slo_target_availability: 0.95,
        max_error_rate: 0.05,
        max_p99_ms: 200.0,
        min_sample_count: 5,
        window_limit: 5,
        severity: RiskLevel::High,
    }];

    let mut bad_batch = Vec::new();
    for i in 0..5 {
        bad_batch.push(SpanRecord {
            trace_id: format!("t-bad-{i}"),
            span_id: format!("s-bad-{i}"),
            service_name: "orders".to_string(),
            operation_name: "GET /orders".to_string(),
            http_route: Some("/orders".to_string()),
            status_code: 500,
            duration_ms: 90.0,
            is_error: true,
            attributes: BTreeMap::new(),
            recorded_at_utc: "2026-11-28T03:00:00Z".to_string(),
        });
    }
    telemetry_store.insert_spans(&bad_batch).unwrap();
    let open_alarms = engine
        .evaluate_service_rules(&telemetry_store, &rules)
        .unwrap();
    assert_eq!(open_alarms.len(), 1);
    let alarm_id = open_alarms[0].alarm_id.clone();

    let mut healthy_batch = Vec::new();
    for i in 0..5 {
        healthy_batch.push(SpanRecord {
            trace_id: format!("t-ok-{i}"),
            span_id: format!("s-ok-{i}"),
            service_name: "orders".to_string(),
            operation_name: "GET /orders".to_string(),
            http_route: Some("/orders".to_string()),
            status_code: 200,
            duration_ms: 18.0,
            is_error: false,
            attributes: BTreeMap::new(),
            recorded_at_utc: "2026-11-28T03:05:00Z".to_string(),
        });
    }
    telemetry_store.insert_spans(&healthy_batch).unwrap();
    let after_recovery = engine
        .evaluate_service_rules(&telemetry_store, &rules)
        .unwrap();
    assert!(after_recovery.is_empty());
    let resolved = alarm_store.get_alarm(&alarm_id).unwrap().unwrap();
    assert_eq!(resolved.state, AlarmState::Resolved);

    // 2. Verify SQS in-flight visibility hiding & S3 non-empty bucket delete conflict (409)
    let emulator = Arc::new(AwsEmulatorServer::new());
    let handle = emulator
        .clone()
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let addr = handle.local_addr();

    let _ = send_http_request(addr, Method::PUT, "/guard-bucket", &[], Bytes::new()).await;
    let _ = send_http_request(addr, Method::PUT, "/guard-bucket/item.txt", &[], "hello").await;
    let del_non_empty =
        send_http_request(addr, Method::DELETE, "/guard-bucket", &[], Bytes::new()).await;
    assert_eq!(del_non_empty.status, 409);

    let create_q = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", "AmazonSQS.CreateQueue"),
        ],
        serde_json::to_vec(&json!({ "QueueName": "vis-check" })).unwrap(),
    )
    .await;
    let q_url = serde_json::from_slice::<Value>(&create_q.body).unwrap()["QueueUrl"]
        .as_str()
        .unwrap()
        .to_string();

    let _ = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", "AmazonSQS.SendMessage"),
        ],
        serde_json::to_vec(&json!({ "QueueUrl": q_url, "MessageBody": "once" })).unwrap(),
    )
    .await;

    let first_recv = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", "AmazonSQS.ReceiveMessage"),
        ],
        serde_json::to_vec(&json!({ "QueueUrl": q_url, "VisibilityTimeout": 60 })).unwrap(),
    )
    .await;
    assert_eq!(
        serde_json::from_slice::<Value>(&first_recv.body).unwrap()["Messages"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Second immediate receive sees 0 messages while the message is in-flight
    let second_recv = send_http_request(
        addr,
        Method::POST,
        "/",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", "AmazonSQS.ReceiveMessage"),
        ],
        serde_json::to_vec(&json!({ "QueueUrl": q_url, "VisibilityTimeout": 60 })).unwrap(),
    )
    .await;
    assert_eq!(
        serde_json::from_slice::<Value>(&second_recv.body).unwrap()["Messages"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    handle.shutdown().await;
}
