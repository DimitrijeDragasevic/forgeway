//! Integration tests for AWS edge header extraction, Lambda presets, `ingest_workload_telemetry`,
//! 9-service `AwsEmulatorServer` `/_makefast/status` + status file persistence, Perses dual
//! `query`+`sql` panel specs, and HTTPS Prometheus scraper SSRF handling.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo};
use mf_protocol::{AwsEmulatorStatus, MakefastConfig};
use mf_telemetry::{
    evaluate_promql_instant, evaluate_promql_range, generate_service_observability,
    ingest_workload_telemetry, list_prometheus_labels, load_emulator_status_file,
    measure_http_workload, parse_emulated_target_preset, scrape_prometheus_endpoint,
    AwsEmulatorServer, HttpBenchmarkTarget, PromEvalResult, TelemetryStore,
};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

async fn start_mock_aws_edge_server(
) -> (SocketAddr, oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().unwrap();
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
    let req_counter = Arc::new(AtomicUsize::new(0));

    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { break };
                    let counter = Arc::clone(&req_counter);
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let counter = Arc::clone(&counter);
                            async move {
                                let seq = counter.fetch_add(1, Ordering::SeqCst);
                                if seq == 0 {
                                    // Simulate Lambda cold start on first request
                                    tokio::time::sleep(Duration::from_millis(25)).await;
                                }
                                let path = req.uri().path().to_string();
                                let (x_cache, pop, body) = if path == "/api/health" {
                                    (
                                        "Miss from cloudfront",
                                        "FRA56-P2",
                                        r#"{"status":"ok","runtime":{"platform":"aws-lambda-arm64","region":"eu-central-1"},"checks":{"database":{"status":"ok","latencyMs":4.25}}}"#,
                                    )
                                } else {
                                    (
                                        if seq.is_multiple_of(2) { "Hit from cloudfront" } else { "RefreshHit from cloudfront" },
                                        if seq.is_multiple_of(2) { "FRA56-P2" } else { "AMS58-P1" },
                                        r#"{"page":"home"}"#,
                                    )
                                };
                                Ok::<_, Infallible>(
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .header("content-type", "application/json")
                                        .header("x-cache", x_cache)
                                        .header("x-amz-cf-pop", pop)
                                        .header("via", "1.1 abc123.cloudfront.net (CloudFront)")
                                        .header("alt-svc", r#"h3=":443"; ma=86400"#)
                                        .header("x-amzn-requestid", format!("req-{seq}"))
                                        .header("x-amz-cf-id", format!("cf-{seq}"))
                                        .body(Full::new(Bytes::from(body)))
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

    (addr, stop_tx, task)
}

#[tokio::test]
async fn live_aws_edge_headers_health_json_presets_and_telemetry_ingestion() {
    assert_eq!(
        parse_emulated_target_preset("aws-lambda-arm64-512").unwrap(),
        ("aws-lambda-arm64-512".to_string(), 0.5, 512)
    );
    assert_eq!(
        parse_emulated_target_preset("aws-lambda-arm64-1024").unwrap(),
        ("aws-lambda-arm64-1024".to_string(), 1.0, 1024)
    );

    let (addr, stop_tx, task) = start_mock_aws_edge_server().await;
    let targets = vec![
        HttpBenchmarkTarget::get("/api/health"),
        HttpBenchmarkTarget::get("/"),
    ];

    let mut measured =
        measure_http_workload("aws-edge-live", &format!("http://{addr}"), &targets, 4, 1)
            .await
            .expect("measure AWS edge workload");
    measured.workload.peak_rss_mb = 184.5;

    let edge = measured
        .workload
        .aws_edge_metrics
        .as_ref()
        .expect("aws_edge_metrics must be populated");
    assert!(edge.cloudfront_detected);
    assert!(edge.http3_advertised);
    assert_eq!(
        edge.edge_pops,
        vec!["AMS58-P1".to_string(), "FRA56-P2".to_string()]
    );
    assert_eq!(edge.cache_hits, 4);
    assert_eq!(edge.cache_misses, 4);
    assert!((edge.cache_hit_rate_pct - 50.0).abs() < 0.01);
    assert!(edge.cold_start_ms.is_some());
    assert!(edge.warm_p50_ms.is_some());
    assert!(edge.cold_start_ms.unwrap() > edge.warm_p50_ms.unwrap());
    assert_eq!(edge.runtime_platform.as_deref(), Some("aws-lambda-arm64"));
    assert_eq!(edge.runtime_region.as_deref(), Some("eu-central-1"));
    assert_eq!(edge.db_health_latency_ms, Some(4.25));

    // Ingest into TelemetryStore and query via PromQL instant + range + console_summary
    let store = TelemetryStore::open_in_memory().expect("open telemetry store");
    let written = ingest_workload_telemetry(&store, "reassistant-web", &measured.workload)
        .expect("ingest workload telemetry");
    assert!(written >= 16);

    let summary = store.console_summary().expect("console summary");
    assert!(summary.total_spans >= 8);
    assert!(summary.total_metrics >= 10);
    assert_eq!(summary.services.len(), 1);
    assert_eq!(summary.services[0].service, "reassistant-web");

    let labels = list_prometheus_labels(&store).expect("list labels");
    assert!(labels.contains(&"__name__".to_string()));
    assert!(labels.contains(&"service".to_string()));

    let cache_hit = evaluate_promql_instant(
        &store,
        r#"aws_cloudfront_cache_hit_ratio{service="reassistant-web"}"#,
        None,
    )
    .expect("query cache hit ratio");
    let PromEvalResult::Vector(v) = cache_hit else {
        panic!("expected vector result");
    };
    assert_eq!(v.len(), 1);
    assert!((v[0].value - 0.5).abs() < 1e-6);

    let rss = evaluate_promql_instant(
        &store,
        r#"aws_lambda_memory_rss_mb{service="reassistant-web"}"#,
        None,
    )
    .expect("query lambda rss");
    let PromEvalResult::Vector(rv) = rss else {
        panic!("expected vector result");
    };
    assert_eq!(rv.len(), 1);
    assert!((rv[0].value - 184.5).abs() < 0.1);

    let now_ms = chrono::Utc::now().timestamp_millis();
    let range = evaluate_promql_range(
        &store,
        r#"sum(rate(http_requests_total{service="reassistant-web"}[5m]))"#,
        now_ms - 5_000,
        now_ms,
        1_000,
    )
    .expect("query range rate");
    let PromEvalResult::Matrix(m) = range else {
        panic!("expected matrix result");
    };
    assert!(!m.is_empty());

    // Perses panels must carry BOTH valid PromQL `"query"` AND ClickHouse `"sql"`
    let cfg = MakefastConfig::named("reassistant-web");
    let obs = generate_service_observability(&cfg, &["reassistant-web".to_string()], 0.99, 250.0);
    assert_eq!(obs.dashboards.len(), 1);
    for (panel_id, panel) in &obs.dashboards[0].spec.panels {
        let q_spec = &panel.spec.queries[0].spec.spec;
        let promql = q_spec
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("panel `{panel_id}` missing PromQL `query` key"));
        let sql = q_spec
            .get("sql")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("panel `{panel_id}` missing ClickHouse `sql` key"));
        assert!(!promql.trim().is_empty());
        assert!(!sql.trim().is_empty());
        evaluate_promql_instant(&store, promql, None)
            .unwrap_or_else(|e| panic!("panel `{panel_id}` PromQL `{promql}` failed: {e}"));
    }

    let _ = stop_tx.send(());
    let _ = task.await;
}

#[tokio::test]
async fn aws_emulator_tracks_all_9_services_status_endpoint_and_persists_status_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let status_path = dir
        .path()
        .join(".makefast")
        .join("aws-emulator-status.json");
    let snap_dir = dir.path().join("emu-snap");

    let server = Arc::new(
        AwsEmulatorServer::new()
            .with_region("eu-central-1")
            .with_status_file(status_path.clone()),
    );
    let handle = Arc::clone(&server)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start aws emulator");
    let base = handle.base_url();
    assert_eq!(
        handle.aws_env().get("AWS_REGION").map(String::as_str),
        Some("eu-central-1")
    );

    // Startup status file must exist with running: true
    let startup_status =
        load_emulator_status_file(&status_path).expect("startup status file persisted");
    assert!(startup_status.running);
    assert_eq!(startup_status.region, "eu-central-1");
    assert_eq!(startup_status.services.len(), 9);

    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();

    // 1. S3: Create bucket + put object
    let r = client
        .request(
            Request::builder()
                .method(Method::PUT)
                .uri(format!("{base}/assets-bucket"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let r = client
        .request(
            Request::builder()
                .method(Method::PUT)
                .uri(format!("{base}/assets-bucket/logo.svg"))
                .body(Full::new(Bytes::from_static(b"<svg/>")))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // 2. SQS: CreateQueue + SendMessage
    let r = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base}/"))
                .header("x-amz-target", "AmazonSQS.CreateQueue")
                .header(header::CONTENT_TYPE, "application/x-amz-json-1.0")
                .body(Full::new(Bytes::from(
                    json!({ "QueueName": "jobs-q" }).to_string(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // 3. DynamoDB: CreateTable
    let r = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base}/"))
                .header("x-amz-target", "DynamoDB_20120810.CreateTable")
                .header(header::CONTENT_TYPE, "application/x-amz-json-1.0")
                .body(Full::new(Bytes::from(
                    json!({
                        "TableName": "sessions",
                        "KeySchema": [{ "AttributeName": "pk", "KeyType": "HASH" }],
                        "AttributeDefinitions": [{ "AttributeName": "pk", "AttributeType": "S" }]
                    })
                    .to_string(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // 4. STS: GetCallerIdentity + AssumeRole
    let r = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base}/"))
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Full::new(Bytes::from_static(
                    b"Action=GetCallerIdentity&Version=2011-06-15",
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // 5. KMS: CreateKey
    let r = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base}/"))
                .header("x-amz-target", "TrentService.CreateKey")
                .header(header::CONTENT_TYPE, "application/x-amz-json-1.1")
                .body(Full::new(Bytes::from(
                    json!({ "Description": "app-key" }).to_string(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // 6. Secrets Manager: CreateSecret
    let r = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base}/"))
                .header("x-amz-target", "secretsmanager.CreateSecret")
                .header(header::CONTENT_TYPE, "application/x-amz-json-1.1")
                .body(Full::new(Bytes::from(
                    json!({ "Name": "prod/db", "SecretString": "s3cr3t" }).to_string(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // 7. SSM: PutParameter
    let r = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base}/"))
                .header("x-amz-target", "AmazonSSM.PutParameter")
                .header(header::CONTENT_TYPE, "application/x-amz-json-1.1")
                .body(Full::new(Bytes::from(
                    json!({ "Name": "/app/env", "Value": "prod", "Type": "String" }).to_string(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // 8. IAM: CreateRole
    let r = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base}/"))
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Full::new(Bytes::from_static(
                    b"Action=CreateRole&RoleName=lambda-exec&AssumeRolePolicyDocument=%7B%7D",
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // 9. EventBridge: PutEvents
    let r = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{base}/"))
                .header("x-amz-target", "AWSEvents.PutEvents")
                .header(header::CONTENT_TYPE, "application/x-amz-json-1.1")
                .body(Full::new(Bytes::from(
                    json!({
                        "Entries": [{
                            "Source": "makefast.app",
                            "DetailType": "deploy",
                            "Detail": "{\"ok\":true}"
                        }]
                    })
                    .to_string(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // Trigger 1 snapshot so snapshot_count increments
    server.snapshot_to_dir(&snap_dir).expect("snapshot to dir");

    // Fetch live `GET /_makefast/status`
    let status_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{base}/_makefast/status"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(status_resp.status(), StatusCode::OK);
    let body_bytes = status_resp.into_body().collect().await.unwrap().to_bytes();
    let live: AwsEmulatorStatus =
        serde_json::from_slice(&body_bytes).expect("parse AwsEmulatorStatus");

    assert!(live.running);
    assert_eq!(live.endpoint, base);
    assert_eq!(live.region, "eu-central-1");
    assert_eq!(live.total_requests, 10);
    assert_eq!(live.total_errors, 0);
    assert_eq!(live.snapshot_count, 1);
    assert_eq!(live.services.len(), 9);

    let by_svc: BTreeMap<String, _> = live
        .services
        .iter()
        .map(|s| (s.service.clone(), s))
        .collect();
    assert_eq!(by_svc["s3"].resources, 1);
    assert_eq!(by_svc["s3"].requests, 2);
    assert!(by_svc["s3"].detail.contains("1 buckets, 1 objects"));
    assert_eq!(by_svc["sqs"].resources, 1);
    assert_eq!(by_svc["sqs"].requests, 1);
    assert_eq!(by_svc["dynamodb"].resources, 1);
    assert_eq!(by_svc["dynamodb"].requests, 1);
    assert_eq!(by_svc["sts"].resources, 1);
    assert_eq!(by_svc["sts"].requests, 1);
    assert!(by_svc["kms"].resources >= 1);
    assert_eq!(by_svc["kms"].requests, 1);
    assert_eq!(by_svc["secretsmanager"].resources, 1);
    assert_eq!(by_svc["secretsmanager"].requests, 1);
    assert_eq!(by_svc["ssm"].resources, 1);
    assert_eq!(by_svc["ssm"].requests, 1);
    assert_eq!(by_svc["iam"].resources, 1);
    assert_eq!(by_svc["iam"].requests, 1);
    assert_eq!(by_svc["events"].resources, 1);
    assert_eq!(by_svc["events"].requests, 1);

    // Shutdown cleanly and verify status file updates to `running: false`
    handle.shutdown().await;
    let after_shutdown =
        load_emulator_status_file(&status_path).expect("shutdown status file persisted");
    assert!(!after_shutdown.running);
    assert_eq!(after_shutdown.total_requests, 10);
    assert_eq!(after_shutdown.snapshot_count, 1);
}

#[tokio::test]
async fn prometheus_scraper_supports_https_scheme_and_blocks_ssrf() {
    let store = TelemetryStore::open_in_memory().unwrap();
    // HTTPS cloud metadata IP must still be blocked by SSRF guard (not scheme rejection!)
    let err = scrape_prometheus_endpoint("https://169.254.169.254/metrics", "svc", &store)
        .await
        .expect_err("HTTPS IMDS must be blocked by SSRF protection");
    assert!(
        err.to_string().contains("SSRF"),
        "expected SSRF error for https IMDS, got: {err}"
    );

    // Unsupported ftp:// scheme must still be rejected cleanly
    let ftp_err = scrape_prometheus_endpoint("ftp://127.0.0.1/metrics", "svc", &store)
        .await
        .expect_err("ftp scheme must be rejected");
    assert!(ftp_err.to_string().contains("unsupported URI scheme"));
}
