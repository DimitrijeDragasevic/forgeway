//! Security & SSE Regression Tests for `fw-ui`:
//! - Exact bound-port loopback Origin CSRF enforcement (rejects cross-port `localhost:3000`)
//! - Required `Content-Type: application/json` on `POST /api/*` routes (`415 Unsupported Media Type`)
//! - Strict CSP (`script-src 'self'` without `'unsafe-inline'`)
//! - Real `GET /api/v1/events` SSE endpoint (`?once=true` and live streaming mutation events)
//! - `GET /api/v1/profiles` returning persisted `FeatureComparisonProfile`s
//! - `WebPushClient` connect-time DNS IP SSRF blocklist (RFC 1918, metadata, CGNAT, ULA, mapped IPv6, loopback)
//! - `WebPushClient` bounded `4 KiB` non-2xx error body read
//! - `PushSubscriptionStore` `1_024` row cap and `2_048` byte endpoint limit
//! - Atomic `0o600` `VapidKeyPair::load_or_generate` + symlink refusal
//! - Interactive TUI alarm banner + footer refresh error status rendering

use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use fw_protocol::{
    ApprovalMode, CloudProvider, DashboardSnapshot, FeatureComparisonProfile, ProtocolError,
    RiskLevel, WorkloadProfile,
};
use fw_telemetry::{
    build_feature_comparison_profile, detect_host_hardware_profile, ActiveAlarm, AlarmState,
};
use fw_ui::{
    draw_dashboard_with_alarms_and_status, is_forbidden_push_ip,
    start_interactive_ui_server_with_vapid, AckAlarmRequest, ApprovePrRequest,
    ConsoleExtendedSnapshot, DestroyForkRequest, InteractiveConsoleHandler, PushSubscriptionStore,
    SubscriberPushKeys, TuiApp, VapidKeyPair, WebPushClient, CONTENT_SECURITY_POLICY,
    MAX_PUSH_ENDPOINT_BYTES, MAX_PUSH_ERROR_BODY_BYTES, MAX_PUSH_STORE_ROWS,
};
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo};
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use serde_json::Value;
use tokio::net::TcpListener;

struct SecurityTestHandler {
    alarms: Mutex<Vec<ActiveAlarm>>,
    profiles: Vec<FeatureComparisonProfile>,
}

impl SecurityTestHandler {
    fn new() -> Self {
        let hw = detect_host_hardware_profile();
        let wl = WorkloadProfile {
            label: "baseline".to_string(),
            origin: "http://127.0.0.1:4100".to_string(),
            total_requests: 20,
            total_errors: 0,
            error_rate: 0.0,
            p50_ms: 4.0,
            p95_ms: 8.0,
            p99_ms: 10.0,
            max_ms: 12.0,
            throughput_rps: 250.0,
            peak_rss_mb: 96.0,
            estimated_cpu_cores_used: 0.5,
            sql_queries_total: 40,
            endpoints: Vec::new(),
            aws_edge_metrics: None,
            cpu_profile: None,
        };
        let profile = build_feature_comparison_profile(
            "sec-demo-app",
            "cache-layer",
            "main",
            "feat/cache",
            Some(9),
            hw,
            None,
            None,
            wl.clone(),
            wl,
            Vec::new(),
            Some("rcpt-sec-01".to_string()),
            true,
        );

        let alarm = ActiveAlarm {
            alarm_id: "alm-sec-1".to_string(),
            rule_id: "api-slo".to_string(),
            service: "api".to_string(),
            severity: RiskLevel::Critical,
            state: AlarmState::Firing,
            title: "SLO breach".to_string(),
            summary: "p99=600ms".to_string(),
            error_rate: 0.05,
            p99_ms: 600.0,
            failing_route: Some("/v1/pay".to_string()),
            triggered_at_utc: "2026-12-07T00:00:00Z".to_string(),
            acknowledged_by: None,
            acknowledged_at_utc: None,
            escalation_level: 1,
            assigned_oncall: Some("sre-1".to_string()),
        };

        Self {
            alarms: Mutex::new(vec![alarm]),
            profiles: vec![profile],
        }
    }
}

impl InteractiveConsoleHandler for SecurityTestHandler {
    fn extended_snapshot(&self) -> Result<ConsoleExtendedSnapshot, ProtocolError> {
        Ok(ConsoleExtendedSnapshot {
            snapshot: DashboardSnapshot {
                project_name: "sec-demo-app".to_string(),
                approval_mode: ApprovalMode::Ask,
                cloud: Some(CloudProvider::Aws),
                public_key_hex: "11".repeat(32),
                active_forks: Vec::new(),
                recent_runs: Vec::new(),
                recent_receipts: Vec::new(),
                recent_incidents: Vec::new(),
                queued_jobs: Vec::new(),
            },
            active_alarms: self.alarms.lock().unwrap().clone(),
            dashboards: Vec::new(),
            changelog: Vec::new(),
            push_subscriptions_count: 0,
            feature_profiles: self.profiles.clone(),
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
        let mut guard = self.alarms.lock().unwrap();
        let alarm = guard
            .iter_mut()
            .find(|a| a.alarm_id == req.alarm_id)
            .ok_or_else(|| ProtocolError::Operation("not found".to_string()))?;
        alarm.state = AlarmState::Acknowledged;
        alarm.acknowledged_by = Some(req.actor);
        Ok(alarm.clone())
    }

    fn approve_pr(&self, _req: ApprovePrRequest) -> Result<Value, ProtocolError> {
        Ok(serde_json::json!({ "ok": true }))
    }

    fn destroy_fork(&self, _req: DestroyForkRequest) -> Result<bool, ProtocolError> {
        Ok(false)
    }
}

#[tokio::test]
async fn cross_port_csrf_content_type_strict_csp_sse_events_and_profiles_api() {
    // 1. Strict CSP must not allow `'unsafe-inline'` in `script-src`!
    assert!(
        CONTENT_SECURITY_POLICY.contains("script-src 'self';"),
        "expected strict script-src 'self' in CSP, got: {CONTENT_SECURITY_POLICY}"
    );
    assert!(
        !CONTENT_SECURITY_POLICY.contains("script-src 'self' 'unsafe-inline'"),
        "CSP must not allow unsafe-inline scripts"
    );

    let token = "sec-hardening-token";
    let handler = Arc::new(SecurityTestHandler::new());
    let server = start_interactive_ui_server_with_vapid(
        "127.0.0.1:0".parse().unwrap(),
        handler,
        Some(token.to_string()),
        VapidKeyPair::generate(),
    )
    .await
    .expect("start server");
    let addr = server.local_addr();
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();

    let ack_payload = Bytes::from(r#"{"alarm_id":"alm-sec-1","actor":"alice"}"#);

    // 2. Cross-port loopback Origin CSRF (`http://localhost:3000` when bound to `addr.port()`) -> 403!
    let wrong_port = if addr.port() == 3000 { 3001 } else { 3000 };
    for evil_loopback in [
        format!("http://localhost:{wrong_port}"),
        format!("http://127.0.0.1:{wrong_port}"),
        format!("http://[::1]:{wrong_port}"),
        "http://localhost".to_string(),
    ] {
        let req = Request::builder()
            .method(Method::POST)
            .uri(format!("http://{addr}/api/actions/ack-alarm"))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::ORIGIN, &evil_loopback)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::new(ack_payload.clone()))
            .unwrap();
        let resp = client.request(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "cross-port origin `{evil_loopback}` must be rejected with 403"
        );
    }

    // 3. Missing or non-JSON Content-Type on state-changing POST -> 415 Unsupported Media Type!
    for bad_ct in [
        None,
        Some("text/plain"),
        Some("application/x-www-form-urlencoded"),
    ] {
        let mut builder = Request::builder()
            .method(Method::POST)
            .uri(format!("http://{addr}/api/actions/ack-alarm"))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::ORIGIN, format!("http://localhost:{}", addr.port()));
        if let Some(ct) = bad_ct {
            builder = builder.header(header::CONTENT_TYPE, ct);
        }
        let resp = client
            .request(builder.body(Full::new(ack_payload.clone())).unwrap())
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "POST with Content-Type `{bad_ct:?}` must return 415"
        );
    }

    // 4. `GET /api/v1/profiles` returns 200 OK with persisted FeatureComparisonProfile!
    let prof_unauth = Request::builder()
        .method(Method::GET)
        .uri(format!("http://{addr}/api/v1/profiles"))
        .body(Full::new(Bytes::new()))
        .unwrap();
    assert_eq!(
        client.request(prof_unauth).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    let prof_req = Request::builder()
        .method(Method::GET)
        .uri(format!("http://{addr}/api/v1/profiles"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Full::new(Bytes::new()))
        .unwrap();
    let prof_resp = client.request(prof_req).await.unwrap();
    assert_eq!(prof_resp.status(), StatusCode::OK);
    let prof_bytes = prof_resp.into_body().collect().await.unwrap().to_bytes();
    let prof_json: Value = serde_json::from_slice(&prof_bytes).unwrap();
    assert_eq!(prof_json["profiles"].as_array().unwrap().len(), 1);
    assert_eq!(prof_json["profiles"][0]["app_name"], "sec-demo-app");

    // 5. `GET /api/v1/events?once=true` returns 200 OK `text/event-stream` connected frame!
    let sse_once_req = Request::builder()
        .method(Method::GET)
        .uri(format!("http://{addr}/api/v1/events?once=true"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Full::new(Bytes::new()))
        .unwrap();
    let sse_once_resp = client.request(sse_once_req).await.unwrap();
    assert_eq!(sse_once_resp.status(), StatusCode::OK);
    assert_eq!(
        sse_once_resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/event-stream")
    );
    let sse_once_body = String::from_utf8(
        sse_once_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(sse_once_body.contains("event: forgeway"));
    assert!(sse_once_body.contains("\"connected\""));

    // 6. Live `GET /api/v1/events` stream delivers `alarm.acknowledged` when exact-port POST succeeds!
    let live_sse_req = Request::builder()
        .method(Method::GET)
        .uri(format!("http://{addr}/api/v1/events"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Full::new(Bytes::new()))
        .unwrap();
    let mut live_sse_resp = client.request(live_sse_req).await.unwrap();
    assert_eq!(live_sse_resp.status(), StatusCode::OK);

    // Read initial connected chunk.
    let first_frame =
        tokio::time::timeout(Duration::from_secs(3), live_sse_resp.body_mut().frame())
            .await
            .expect("connected SSE frame timeout")
            .expect("stream open")
            .expect("frame ok");
    let first_txt = String::from_utf8(first_frame.into_data().unwrap().to_vec()).unwrap();
    assert!(first_txt.contains("\"connected\""));

    // Trigger valid exact-port `POST /api/actions/ack-alarm` with `http://[::1]:<port>` + JSON.
    let ok_req = Request::builder()
        .method(Method::POST)
        .uri(format!("http://{addr}/api/actions/ack-alarm"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::ORIGIN, format!("http://[::1]:{}", addr.port()))
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .body(Full::new(ack_payload))
        .unwrap();
    let ok_resp = client.request(ok_req).await.unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);

    let second_frame =
        tokio::time::timeout(Duration::from_secs(3), live_sse_resp.body_mut().frame())
            .await
            .expect("action SSE frame timeout")
            .expect("stream open")
            .expect("frame ok");
    let second_txt = String::from_utf8(second_frame.into_data().unwrap().to_vec()).unwrap();
    assert!(
        second_txt.contains("alarm.acknowledged"),
        "expected alarm.acknowledged event, got: {second_txt}"
    );

    drop(live_sse_resp);
    server.shutdown().await;
}

#[tokio::test]
async fn web_push_ssrf_ip_rejection_bounded_error_body_store_caps_and_atomic_vapid_perms() {
    // 1. SSRF IP classification across private RFC 1918, metadata, CGNAT, ULA, IPv4-mapped IPv6, and loopback
    for ip_str in [
        "10.0.0.1",
        "172.16.12.5",
        "192.168.1.10",
        "169.254.169.254",
        "100.64.0.1",
        "100.100.100.200",
        "0.0.0.0",
        "224.0.0.1",
        "fd00:ec2::254",
        "fe80::1",
        "::ffff:127.0.0.1",
        "::ffff:169.254.169.254",
        "::ffff:10.0.0.8",
        "127.0.0.1",
        "::1",
    ] {
        let ip: IpAddr = ip_str.parse().unwrap();
        assert!(
            is_forbidden_push_ip(ip, false),
            "IP {ip_str} must be blocked by default SSRF guard"
        );
    }
    // Public internet IP allowed
    assert!(!is_forbidden_push_ip(
        "93.184.216.34".parse().unwrap(),
        false
    ));
    assert!(!is_forbidden_push_ip(
        "2606:2800:220:1:248:1893:25c8:1946".parse().unwrap(),
        false
    ));
    // Loopback allowed ONLY with explicit test opt-in, while private/metadata remain blocked!
    assert!(!is_forbidden_push_ip("127.0.0.1".parse().unwrap(), true));
    assert!(is_forbidden_push_ip(
        "169.254.169.254".parse().unwrap(),
        true
    ));
    assert!(is_forbidden_push_ip("10.0.0.1".parse().unwrap(), true));

    // 2. Live WebPushClient rejects loopback and private IPs before connecting!
    let vapid = VapidKeyPair::generate();
    let sub_keys = SubscriberPushKeys::generate();
    let default_client = WebPushClient::new(vapid.clone(), "mailto:ops@forgeway.local").unwrap();

    for blocked_url in [
        "https://127.0.0.1:443/push",
        "https://10.0.0.5:443/push",
        "https://192.168.1.2/push",
        "https://169.254.169.254/latest/meta-data",
        "https://[::ffff:127.0.0.1]/push",
    ] {
        let sub = sub_keys.to_subscription_request(blocked_url);
        let err = default_client
            .send_to_subscription(&sub, b"hello")
            .await
            .expect_err("SSRF endpoint must be rejected");
        assert!(
            err.to_string().contains("SSRF") || err.to_string().contains("forbidden"),
            "expected SSRF/forbidden error for `{blocked_url}`, got: {err}"
        );
    }

    // 3. Bounded 4 KiB error body read on non-2xx push responses
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let err_addr: SocketAddr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            let io = TokioIo::new(stream);
            let svc = service_fn(|_req: Request<Incoming>| async move {
                let giant = "E".repeat(64 * 1024);
                Ok::<_, Infallible>(
                    Response::builder()
                        .status(StatusCode::INTERNAL_SERVER_ERROR)
                        .body(Full::new(Bytes::from(giant)))
                        .unwrap(),
                )
            });
            let _ = http1::Builder::new().serve_connection(io, svc).await;
        }
    });

    let test_client = WebPushClient::new(vapid, "mailto:ops@forgeway.local")
        .unwrap()
        .with_allow_loopback_for_tests(true)
        .with_allow_insecure_http_for_tests(true);
    let err_sub = sub_keys.to_subscription_request(format!("http://{err_addr}/fail"));
    let err = test_client
        .send_to_subscription(&err_sub, b"test")
        .await
        .expect_err("500 response should return Err");
    let err_msg = err.to_string();
    assert!(err_msg.contains("HTTP 500"));
    assert!(
        err_msg.len() <= MAX_PUSH_ERROR_BODY_BYTES + 256,
        "error message exceeded bounded 4 KiB cap (got {} bytes)",
        err_msg.len()
    );
    let _ = srv.await;

    // 4. PushSubscriptionStore endpoint length limit (<= 2048 bytes) & 1024 row cap
    let store = PushSubscriptionStore::open_in_memory().unwrap();
    let oversized_ep = format!(
        "https://push.example/{}",
        "x".repeat(MAX_PUSH_ENDPOINT_BYTES)
    );
    assert!(
        store
            .upsert(&sub_keys.to_subscription_request(oversized_ep))
            .is_err(),
        "endpoint > 2048 bytes must be rejected"
    );

    for i in 0..(MAX_PUSH_STORE_ROWS + 8) {
        let ep = format!("https://push.example/sub/{i:05}");
        let count = store.upsert(&sub_keys.to_subscription_request(ep)).unwrap();
        assert!(count <= MAX_PUSH_STORE_ROWS);
    }
    assert_eq!(store.len().unwrap(), MAX_PUSH_STORE_ROWS);

    // 5. VapidKeyPair::load_or_generate atomic 0o600 permissions & symlink refusal on Unix
    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("vapid.key");
        let _kp = VapidKeyPair::load_or_generate(&key_path).unwrap();
        let mode = std::fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "VAPID key file must be created with 0o600");

        let link_path = dir.path().join("vapid-link.key");
        symlink(&key_path, &link_path).unwrap();
        assert!(
            VapidKeyPair::load_or_generate(&link_path).is_err(),
            "VapidKeyPair::load_or_generate must refuse symlinks"
        );
    }
}

#[test]
fn tui_renders_firing_alarms_and_nonfatal_footer_refresh_error() {
    let snap = DashboardSnapshot {
        project_name: "tui-alarm-test".to_string(),
        approval_mode: ApprovalMode::Ask,
        cloud: Some(CloudProvider::Aws),
        public_key_hex: "aa".repeat(32),
        active_forks: Vec::new(),
        recent_runs: Vec::new(),
        recent_receipts: Vec::new(),
        recent_incidents: Vec::new(),
        queued_jobs: Vec::new(),
    };
    let alarm = ActiveAlarm {
        alarm_id: "alm-live-01".to_string(),
        rule_id: "r1".to_string(),
        service: "orders-api".to_string(),
        severity: RiskLevel::Critical,
        state: AlarmState::Firing,
        title: "High 5xx rate".to_string(),
        summary: "err=5%".to_string(),
        error_rate: 0.05,
        p99_ms: 420.0,
        failing_route: Some("/orders".to_string()),
        triggered_at_utc: "2026-12-07T00:00:00Z".to_string(),
        acknowledged_by: None,
        acknowledged_at_utc: None,
        escalation_level: 1,
        assigned_oncall: Some("oncall-a".to_string()),
    };

    let backend = TestBackend::new(140, 28);
    let mut terminal = Terminal::new(backend).unwrap();
    let app = TuiApp::new();
    terminal
        .draw(|f| {
            draw_dashboard_with_alarms_and_status(
                f,
                &snap,
                std::slice::from_ref(&alarm),
                &app,
                Some("Refresh failed: sqlite locked"),
            );
        })
        .unwrap();

    let buf = terminal.backend().buffer();
    let mut rendered = String::new();
    for y in 0..28 {
        for x in 0..140 {
            if let Some(c) = buf.cell((x, y)) {
                rendered.push_str(c.symbol());
            }
        }
        rendered.push('\n');
    }
    assert!(rendered.contains("[ALARM FIRING]"));
    assert!(rendered.contains("orders-api"));
    assert!(rendered.contains("Refresh failed: sqlite locked"));
}
