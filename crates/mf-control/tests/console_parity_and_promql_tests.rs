//! Integration tests verifying `ControlPlaneServer` (`makefast serve`) full console parity
//! with `mf-ui` (`makefast ui`):
//! - Populated `cloud`, `recent_incidents`, `active_alarms`, `dashboards`,
//!   `push_subscriptions_count`, `telemetry_summary`, `aws_emulator`, and `aws_live`
//! - Live PromQL APIs (`/api/v1/query`, `/api/v1/query_range`, `/api/v1/labels`, `/api/v1/telemetry/summary`)
//! - Interactive console actions (`/api/actions/ack-alarm`, `/api/actions/approve-pr`,
//!   `/api/actions/destroy-fork`, `/api/push/subscribe`, `/api/push/vapid-public-key`)
//! - CSRF `Origin` `403`, Bearer auth `401`, and `Content-Type` `415` guards.

use std::collections::BTreeMap;
use std::sync::Arc;

use bytes::Bytes;
use http::{header, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use mf_control::{
    ActionAuditStore, ClusterJobSigner, ControlPlaneConfig, ControlPlaneServer, JobQueue,
};
use mf_forge_mcp::StateStore;
use mf_gate::ReceiptSigner;
use mf_incident::IncidentStore;
use mf_protocol::{
    now_utc_rfc3339, AlertSource, ApprovalMode, AwsDeploymentConfig, CloudProvider,
    DashboardSnapshot, ForkHandle, IncidentAlert, IncidentReport, IncidentReproStatus,
    MakefastConfig, RiskLevel, StorageBackendKind,
};
use mf_telemetry::{
    ActiveAlarm, AlarmState, AlarmStore, AwsEmulatorServer, MetricPoint, SpanRecord, TelemetryStore,
};
use mf_ui::{
    AckAlarmRequest, ApprovePrRequest, ConsoleExtendedSnapshot, DestroyForkRequest,
    PushSubscriptionRequest, PushSubscriptionStore, VapidKeyPair,
};
use serde_json::Value;

async fn send_req(
    base: &str,
    method: Method,
    path: &str,
    bearer: Option<&str>,
    origin: Option<&str>,
    content_type: Option<&str>,
    body: Bytes,
) -> (StatusCode, Value) {
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();
    let mut b = Request::builder()
        .method(method)
        .uri(format!("{base}{path}"));
    if let Some(tok) = bearer {
        b = b.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    if let Some(orig) = origin {
        b = b.header(header::ORIGIN, orig);
    }
    if let Some(ct) = content_type {
        b = b.header(header::CONTENT_TYPE, ct);
    }
    let resp = client
        .request(b.body(Full::new(body)).unwrap())
        .await
        .expect("send request");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let parsed: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, parsed)
}

#[tokio::test]
async fn control_plane_full_console_promql_and_action_parity() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let queue = Arc::new(JobQueue::open_in_memory().unwrap());
    let state_store = Arc::new(StateStore::open_in_memory().unwrap());
    let telemetry_store = Arc::new(TelemetryStore::open_in_memory().unwrap());
    let alarm_store = Arc::new(AlarmStore::open_in_memory().unwrap());
    let incident_store = Arc::new(IncidentStore::open_in_memory().unwrap());
    let push_store = Arc::new(PushSubscriptionStore::open_in_memory().unwrap());
    let audit_store = Arc::new(ActionAuditStore::open_in_memory().unwrap());
    let signer = ReceiptSigner::from_seed_bytes([0x5Au8; 32]);
    let job_signer = Arc::new(ClusterJobSigner::from_receipt_signer(signer.clone()));
    let vapid_keys = VapidKeyPair::generate();
    let expected_vapid_pub = vapid_keys.public_key_base64url();

    // Seed fork, incident, alarm, spans, metrics, and AWS emulator status file
    state_store
        .upsert_fork(&ForkHandle {
            fork_id: "fork-cp-1".to_string(),
            created_at_utc: now_utc_rfc3339(),
            source_dir: "/src".to_string(),
            fork_dir: "/forks/fork-cp-1".to_string(),
            backend_used: StorageBackendKind::ApfsClone,
            duration_ms: 8,
            physical_delta_bytes: 1024,
            logical_bytes: 65536,
            db_port: Some(15432),
            virtual_time_offset_sec: 0,
            network_sealed: true,
            egress_stub_endpoint: None,
            masking: None,
        })
        .unwrap();

    incident_store
        .save_incident(&IncidentReport {
            incident_id: "inc-cp-1".to_string(),
            alert: IncidentAlert {
                incident_id: "inc-cp-1".to_string(),
                source: AlertSource::OpenTelemetry,
                service: "reassistant-web".to_string(),
                title: "Elevated 5xx".to_string(),
                triggered_at_utc: now_utc_rfc3339(),
                failing_route: Some("/api/health".to_string()),
                error_rate_pct: Some(3.2),
                metadata: BTreeMap::new(),
            },
            selected_snapshot_id: None,
            repro_fork_id: None,
            status: IncidentReproStatus::Pending,
            failing_exchange_ids: Vec::new(),
            before_5xx_count: 2,
            after_5xx_count: None,
            proven_fix_commit: None,
            receipt_id: None,
            pr_title: None,
            pr_body_markdown: None,
        })
        .unwrap();

    alarm_store
        .save_alarm(&ActiveAlarm {
            alarm_id: "alm-cp-1".to_string(),
            rule_id: "reassistant-web-slo".to_string(),
            service: "reassistant-web".to_string(),
            severity: RiskLevel::Critical,
            state: AlarmState::Firing,
            title: "SLO Breach".to_string(),
            summary: "error_rate=3.2%".to_string(),
            error_rate: 0.032,
            p99_ms: 340.0,
            failing_route: Some("/api/health".to_string()),
            triggered_at_utc: now_utc_rfc3339(),
            acknowledged_by: None,
            acknowledged_at_utc: None,
            escalation_level: 0,
            assigned_oncall: Some("oncall-primary".to_string()),
        })
        .unwrap();

    let now_s = chrono::Utc::now().timestamp();
    let ts_a = chrono::DateTime::<chrono::Utc>::from_timestamp(now_s - 20, 0)
        .unwrap()
        .to_rfc3339();
    let ts_b = chrono::DateTime::<chrono::Utc>::from_timestamp(now_s, 0)
        .unwrap()
        .to_rfc3339();
    telemetry_store
        .insert_spans(&[SpanRecord {
            trace_id: "a".repeat(32),
            span_id: "b".repeat(16),
            service_name: "reassistant-web".to_string(),
            operation_name: "GET /api/health".to_string(),
            http_route: Some("/api/health".to_string()),
            status_code: 200,
            duration_ms: 42.0,
            is_error: false,
            attributes: BTreeMap::new(),
            recorded_at_utc: ts_b.clone(),
        }])
        .unwrap();
    telemetry_store
        .insert_metrics(&[
            MetricPoint {
                service_name: "reassistant-web".to_string(),
                metric_name: "http_requests_total".to_string(),
                labels: BTreeMap::from([("route".to_string(), "/api/health".to_string())]),
                value: 10.0,
                recorded_at_utc: ts_a,
            },
            MetricPoint {
                service_name: "reassistant-web".to_string(),
                metric_name: "http_requests_total".to_string(),
                labels: BTreeMap::from([("route".to_string(), "/api/health".to_string())]),
                value: 30.0,
                recorded_at_utc: ts_b,
            },
        ])
        .unwrap();

    // Persist an AWS emulator status file under tmp/.makefast/aws-emulator-status.json
    let emu = AwsEmulatorServer::new().with_region("eu-central-1");
    emu.save_status_file(
        &tmp.path()
            .join(".makefast")
            .join("aws-emulator-status.json"),
    )
    .unwrap();

    let mut cfg = MakefastConfig::named("reassistant-web");
    cfg.project.cloud = Some(CloudProvider::Aws);
    cfg.approval.mode = ApprovalMode::Ask;
    cfg.aws = AwsDeploymentConfig {
        account_id: Some("123456789012".to_string()),
        region: Some("eu-central-1".to_string()),
        architecture: Some("aws-lambda-arm64".to_string()),
        live_url: Some("https://reassistant.ai".to_string()),
        cloudfront_distribution_id: Some("E1234567890".to_string()),
        cloudfront_domain: Some("d1234.cloudfront.net".to_string()),
        lambda_function_name: Some("reassistant-ssr".to_string()),
        ..Default::default()
    };

    let token = "cp-parity-token-2026";
    let server = Arc::new(
        ControlPlaneServer::new(
            Arc::clone(&queue),
            Arc::clone(&state_store),
            Arc::clone(&job_signer),
            ControlPlaneConfig {
                webhook_secret: None,
                agent_bearer_token: Some(token.to_string()),
            },
        )
        .with_makefast_config(cfg)
        .with_repo_root(tmp.path().to_path_buf())
        .with_telemetry_store(Arc::clone(&telemetry_store))
        .with_alarm_store(Arc::clone(&alarm_store))
        .with_incident_store(Arc::clone(&incident_store))
        .with_push_store(Arc::clone(&push_store))
        .with_vapid_keys(vapid_keys)
        .with_audit_store(Arc::clone(&audit_store), signer),
    );
    let handle = Arc::clone(&server)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start control plane");
    let base = format!("http://{}", handle.local_addr());

    // 1. `/api/snapshot` carries `cloud: Aws` and `recent_incidents`
    let (st, snap_val) = send_req(
        &base,
        Method::GET,
        "/api/snapshot",
        Some(token),
        None,
        None,
        Bytes::new(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let snap: DashboardSnapshot = serde_json::from_value(snap_val).unwrap();
    assert_eq!(snap.cloud, Some(CloudProvider::Aws));
    assert_eq!(snap.recent_incidents.len(), 1);
    assert_eq!(snap.recent_incidents[0].incident_id, "inc-cp-1");

    // 2. `/api/extended-snapshot` carries alarms, dashboards, telemetry_summary, aws_emulator, aws_live
    let (st, ext_val) = send_req(
        &base,
        Method::GET,
        "/api/extended-snapshot",
        Some(token),
        None,
        None,
        Bytes::new(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ext: ConsoleExtendedSnapshot = serde_json::from_value(ext_val).unwrap();
    assert_eq!(ext.active_alarms.len(), 1);
    assert_eq!(ext.active_alarms[0].alarm_id, "alm-cp-1");
    assert!(!ext.dashboards.is_empty());
    assert_eq!(ext.telemetry_summary.total_spans, 1);
    assert_eq!(ext.telemetry_summary.total_metrics, 2);
    assert_eq!(ext.aws_emulator.as_ref().map(|e| e.services.len()), Some(9));
    assert_eq!(
        ext.aws_live.as_ref().and_then(|a| a.live_url.as_deref()),
        Some("https://reassistant.ai")
    );

    // 3. PromQL instant, range, labels, and telemetry summary
    let (st, q_val) = send_req(
        &base,
        Method::GET,
        "/api/v1/query?query=http_requests_total",
        Some(token),
        None,
        None,
        Bytes::new(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(q_val["status"], "success");
    assert_eq!(q_val["data"]["resultType"], "vector");
    assert_eq!(q_val["data"]["result"][0]["value"][1], "30");

    let (st, qr_val) = send_req(
        &base,
        Method::GET,
        &format!(
            "/api/v1/query_range?query=rate%28http_requests_total%5B5m%5D%29&start={}&end={}&step=5s",
            now_s - 10,
            now_s
        ),
        Some(token),
        None,
        None,
        Bytes::new(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(qr_val["status"], "success");
    assert_eq!(qr_val["data"]["resultType"], "matrix");
    assert!(!qr_val["data"]["result"].as_array().unwrap().is_empty());

    let (st, lbl_val) = send_req(
        &base,
        Method::GET,
        "/api/v1/labels",
        Some(token),
        None,
        None,
        Bytes::new(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(lbl_val["status"], "success");
    let labels = lbl_val["data"].as_array().unwrap();
    assert!(labels.iter().any(|v| v == "service"));

    let (st, sum_val) = send_req(
        &base,
        Method::GET,
        "/api/v1/telemetry/summary",
        Some(token),
        None,
        None,
        Bytes::new(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sum_val["total_spans"], 1);
    assert_eq!(sum_val["total_metrics"], 2);

    // 4. VAPID public key
    let (st, vapid_val) = send_req(
        &base,
        Method::GET,
        "/api/push/vapid-public-key",
        None,
        None,
        None,
        Bytes::new(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(vapid_val["public_key"], expected_vapid_pub);

    // 5. Security checks on POST console actions: CSRF 403, missing Bearer 401, non-JSON Content-Type 415
    let (st, _) = send_req(
        &base,
        Method::POST,
        "/api/actions/ack-alarm",
        Some(token),
        Some("https://evil.example"),
        Some("application/json"),
        Bytes::from(r#"{"alarm_id":"alm-cp-1","actor":"alice"}"#),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = send_req(
        &base,
        Method::POST,
        "/api/actions/ack-alarm",
        None,
        Some(&base),
        Some("application/json"),
        Bytes::from(r#"{"alarm_id":"alm-cp-1","actor":"alice"}"#),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let (st, _) = send_req(
        &base,
        Method::POST,
        "/api/actions/ack-alarm",
        Some(token),
        Some(&base),
        Some("text/plain"),
        Bytes::from(r#"{"alarm_id":"alm-cp-1","actor":"alice"}"#),
    )
    .await;
    assert_eq!(st, StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // 6. Real POST mutations: ack-alarm, approve-pr, destroy-fork, push/subscribe
    let (st, ack_val) = send_req(
        &base,
        Method::POST,
        "/api/actions/ack-alarm",
        Some(token),
        Some(&base),
        Some("application/json"),
        Bytes::from(
            serde_json::to_vec(&AckAlarmRequest {
                alarm_id: "alm-cp-1".to_string(),
                actor: "sre-alice".to_string(),
            })
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ack_val["acknowledged"], true);
    assert_eq!(ack_val["alarm"]["state"], "acknowledged");

    let (st, pr_val) = send_req(
        &base,
        Method::POST,
        "/api/actions/approve-pr",
        Some(token),
        Some(&base),
        Some("application/json"),
        Bytes::from(
            serde_json::to_vec(&ApprovePrRequest {
                repo: "acme/reassistant".to_string(),
                pr_number: 12,
                commit_sha: "abc12345".to_string(),
                actor: "staff-eng".to_string(),
                approved: true,
            })
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pr_val["recorded"], true);

    let (st, fk_val) = send_req(
        &base,
        Method::POST,
        "/api/actions/destroy-fork",
        Some(token),
        Some(&base),
        Some("application/json"),
        Bytes::from(
            serde_json::to_vec(&DestroyForkRequest {
                fork_id: "fork-cp-1".to_string(),
            })
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(fk_val["removed"], true);

    let (st, sub_val) = send_req(
        &base,
        Method::POST,
        "/api/push/subscribe",
        Some(token),
        Some(&base),
        Some("application/json"),
        Bytes::from(
            serde_json::to_vec(&PushSubscriptionRequest {
                endpoint: "local-push://cp-browser".to_string(),
                p256dh: "BNcRdreALRFXTkOOUHK1EtK2wtaz5Ry4YfYCA_0QTpQtUbVlUls0VJXg7A8u-Ts1XbjhazAkj7I99e8QcYP7DkM".to_string(),
                auth: "tBHItJI5svbpez7KI4CCXg".to_string(),
            })
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sub_val["subscribed"], true);
    assert_eq!(sub_val["push_subscriptions_count"], 1);

    // Re-check extended snapshot confirms every mutation took effect
    let (st, ext_after_val) = send_req(
        &base,
        Method::GET,
        "/api/extended-snapshot",
        Some(token),
        None,
        None,
        Bytes::new(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ext_after: ConsoleExtendedSnapshot = serde_json::from_value(ext_after_val).unwrap();
    assert_eq!(ext_after.active_alarms[0].state, AlarmState::Acknowledged);
    assert!(ext_after.snapshot.active_forks.is_empty());
    assert_eq!(ext_after.push_subscriptions_count, 1);

    handle.shutdown().await;
}
