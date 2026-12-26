//! Integration tests for Subsystem 6 (`fw-ui`):
//! - `start_interactive_ui_server` strict CSP, zero external URLs, zero `innerHTML`
//! - `GET /api/extended-snapshot`, `POST /api/actions/ack-alarm`, `POST /api/actions/approve-pr`,
//!   `POST /api/actions/destroy-fork`, and `POST /api/push/subscribe`
//! - Cross-origin `Origin: https://evil.example` `403` CSRF rejection & `401` Bearer token guard
//! - `render_snapshot_with_alarms_headless` rendering `[ALARM FIRING]` in `ratatui`

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use fw_gate::{sign_changelog_entry, ChangeLogRecordInput, ReceiptSigner, SignedChangeLogEntry};
use fw_protocol::{
    ApprovalConfig, ApprovalMode, BrowserPolicyConfig, CloudProvider, DashboardSnapshot,
    ForgewayConfig, ForkHandle, ForkPolicyConfig, GateAction, ProjectConfig, ProtocolError,
    ReplayPolicyConfig, RiskLevel, StorageBackendKind,
};
use fw_telemetry::{generate_service_observability, ActiveAlarm, AlarmState, PersesDashboardSpec};
use fw_ui::{
    render_snapshot_with_alarms_headless, start_interactive_ui_server, AckAlarmRequest,
    ApprovePrRequest, ConsoleExtendedSnapshot, DestroyForkRequest, InteractiveConsoleHandler,
    PushSubscriptionRequest, TuiTab, CONTENT_SECURITY_POLICY, ICON_SVG, INDEX_HTML, MANIFEST_JSON,
    SERVICE_WORKER_JS,
};
use http::{header, HeaderMap, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};

struct MockInteractiveState {
    snapshot: DashboardSnapshot,
    alarms: Vec<ActiveAlarm>,
    dashboards: Vec<PersesDashboardSpec>,
    changelog: Vec<SignedChangeLogEntry>,
    approvals: Vec<ApprovePrRequest>,
}

struct MockInteractiveConsole {
    state: Mutex<MockInteractiveState>,
}

impl MockInteractiveConsole {
    fn new() -> Self {
        let signer = ReceiptSigner::from_seed_bytes([0xABu8; 32]);
        let cfg = ForgewayConfig {
            project: ProjectConfig {
                name: "payments-core".to_string(),
                default_branch: "main".to_string(),
                cloud: Some(CloudProvider::Aws),
            },
            iac: Default::default(),
            approval: ApprovalConfig::default(),
            app: Default::default(),
            fork: ForkPolicyConfig::default(),
            database: None,
            services: Vec::new(),
            replay: ReplayPolicyConfig::default(),
            browser: BrowserPolicyConfig::default(),
            aws: Default::default(),
            genai: Default::default(),
            verify: Default::default(),
            invariants: Vec::new(),
        };
        let obs_bundle =
            generate_service_observability(&cfg, &["payments-api".to_string()], 0.999, 200.0);
        let chg = sign_changelog_entry(
            &signer,
            ChangeLogRecordInput {
                repo: "acme/payments".to_string(),
                pr_number: Some(42),
                commit_sha: "c0ffee42".to_string(),
                what_changed: "Add idempotency key index".to_string(),
                why_changed: "Prevent duplicate charge retries".to_string(),
                checks_ran: vec![
                    "tri-fork-replay".to_string(),
                    "sql-migration-lint".to_string(),
                ],
                ai_council_passed: true,
                approved_by: "staff-sre".to_string(),
                approval_source: "console".to_string(),
                gate_action: GateAction::AutoMergeAllowed,
                receipt_id: Some("rcpt-42".to_string()),
            },
        )
        .expect("sign changelog");

        let snapshot = DashboardSnapshot {
            project_name: "payments-core".to_string(),
            approval_mode: ApprovalMode::Ask,
            cloud: Some(CloudProvider::Aws),
            public_key_hex: signer.public_key_hex(),
            active_forks: vec![ForkHandle {
                fork_id: "fork-s6-1".to_string(),
                created_at_utc: "2026-11-28T01:00:00Z".to_string(),
                source_dir: "/golden".to_string(),
                fork_dir: "/forks/fork-s6-1".to_string(),
                backend_used: StorageBackendKind::ApfsClone,
                duration_ms: 12,
                physical_delta_bytes: 4096,
                logical_bytes: 1_048_576,
                db_port: Some(15432),
                virtual_time_offset_sec: 0,
                network_sealed: true,
                egress_stub_endpoint: None,
                masking: None,
            }],
            recent_runs: Vec::new(),
            recent_receipts: Vec::new(),
            recent_incidents: Vec::new(),
            queued_jobs: Vec::new(),
        };

        let alarms = vec![ActiveAlarm {
            alarm_id: "alm-burn-01".to_string(),
            rule_id: "payments-api-slo-burn".to_string(),
            service: "payments-api".to_string(),
            severity: RiskLevel::Critical,
            state: AlarmState::Firing,
            title: "[SLO Breach] payments-api 5xx error rate exceeded 0.10% budget".to_string(),
            summary: "Observed error_rate=4.50%, p99=410.0ms".to_string(),
            error_rate: 0.045,
            p99_ms: 410.0,
            failing_route: Some("POST /v1/charges".to_string()),
            triggered_at_utc: "2026-11-28T01:05:00Z".to_string(),
            acknowledged_by: None,
            acknowledged_at_utc: None,
            escalation_level: 1,
            assigned_oncall: Some("sre-primary".to_string()),
        }];

        Self {
            state: Mutex::new(MockInteractiveState {
                snapshot,
                alarms,
                dashboards: obs_bundle.dashboards,
                changelog: vec![chg],
                approvals: Vec::new(),
            }),
        }
    }
}

impl InteractiveConsoleHandler for MockInteractiveConsole {
    fn extended_snapshot(&self) -> Result<ConsoleExtendedSnapshot, ProtocolError> {
        let guard = self.state.lock().unwrap();
        Ok(ConsoleExtendedSnapshot {
            snapshot: guard.snapshot.clone(),
            active_alarms: guard.alarms.clone(),
            dashboards: guard.dashboards.clone(),
            changelog: guard.changelog.clone(),
            push_subscriptions_count: 0,
            feature_profiles: Vec::new(),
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
        let mut guard = self.state.lock().unwrap();
        let alarm = guard
            .alarms
            .iter_mut()
            .find(|a| a.alarm_id == req.alarm_id)
            .ok_or_else(|| ProtocolError::Operation(format!("alarm {} not found", req.alarm_id)))?;
        alarm.state = AlarmState::Acknowledged;
        alarm.acknowledged_by = Some(req.actor);
        alarm.acknowledged_at_utc = Some("2026-11-28T01:06:00Z".to_string());
        Ok(alarm.clone())
    }

    fn approve_pr(&self, req: ApprovePrRequest) -> Result<Value, ProtocolError> {
        let mut guard = self.state.lock().unwrap();
        guard.approvals.push(req.clone());
        Ok(json!({
            "total_recorded_approvals": guard.approvals.len(),
        }))
    }

    fn destroy_fork(&self, req: DestroyForkRequest) -> Result<bool, ProtocolError> {
        let mut guard = self.state.lock().unwrap();
        let before = guard.snapshot.active_forks.len();
        guard
            .snapshot
            .active_forks
            .retain(|f| f.fork_id != req.fork_id);
        Ok(guard.snapshot.active_forks.len() < before)
    }
}

async fn send_req(
    addr: SocketAddr,
    method: Method,
    path: &str,
    bearer: Option<&str>,
    origin: Option<&str>,
    body: Bytes,
) -> (StatusCode, HeaderMap, String) {
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();
    let mut builder = Request::builder()
        .method(method)
        .uri(format!("http://{addr}{path}"));
    if let Some(tok) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    if let Some(orig) = origin {
        builder = builder.header(header::ORIGIN, orig);
    }
    if !body.is_empty() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    let req = builder.body(Full::new(body)).expect("build request");
    let resp = client.request(req).await.expect("send request");
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8(bytes.to_vec()).unwrap_or_default();
    (status, headers, text)
}

#[tokio::test]
async fn interactive_console_csp_air_gap_csrf_bearer_actions_and_pwa_push() {
    for (name, asset) in [
        ("INDEX_HTML", INDEX_HTML),
        ("MANIFEST_JSON", MANIFEST_JSON),
        ("SERVICE_WORKER_JS", SERVICE_WORKER_JS),
        ("ICON_SVG", ICON_SVG),
    ] {
        if name == "ICON_SVG" {
            for (idx, _) in asset.match_indices("http://") {
                let snippet = &asset[idx..(idx + 28).min(asset.len())];
                assert!(
                    snippet.starts_with("http://www.w3.org/"),
                    "{name} contains non-W3C http:// URL: {snippet}"
                );
            }
        } else {
            assert!(!asset.contains("http://"), "{name} contains http://");
        }
        assert!(!asset.contains("https://"), "{name} contains https://");
    }
    assert!(!INDEX_HTML.contains("innerHTML"));
    assert!(
        INDEX_HTML.contains("Alarms &amp; Dashboards")
            || INDEX_HTML.contains("Alarms & Dashboards")
    );
    assert!(
        INDEX_HTML.contains("Change Log &amp; Approvals")
            || INDEX_HTML.contains("Change Log & Approvals")
    );
    assert!(INDEX_HTML.contains("active-alarm-banner"));
    assert!(SERVICE_WORKER_JS.contains("addEventListener('push'"));
    assert!(SERVICE_WORKER_JS.contains("showNotification"));

    let handler = Arc::new(MockInteractiveConsole::new());
    let token = "ui-secret-oidc-bearer-2026";
    let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let server = start_interactive_ui_server(bind, handler.clone(), Some(token.to_string()))
        .await
        .expect("start interactive ui server");
    let addr = server.local_addr();

    // 1. Public shell `/` serves strict CSP and nosniff
    let (status, headers, html) = send_req(addr, Method::GET, "/", None, None, Bytes::new()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some(CONTENT_SECURITY_POLICY)
    );
    assert_eq!(
        headers
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert!(!html.contains("https://") && !html.contains("http://"));

    // 2. Unauthorized `401` when Bearer token is missing or invalid
    let (status, _, _) = send_req(
        addr,
        Method::GET,
        "/api/extended-snapshot",
        None,
        None,
        Bytes::new(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, _) = send_req(
        addr,
        Method::POST,
        "/api/actions/ack-alarm",
        Some("wrong-token"),
        None,
        Bytes::from(r#"{"alarm_id":"alm-burn-01","actor":"alice"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 3. Cross-origin `Origin: https://evil.example` rejected with `403 Forbidden`
    let (status, _, _) = send_req(
        addr,
        Method::POST,
        "/api/actions/ack-alarm",
        Some(token),
        Some("https://evil.example"),
        Bytes::from(r#"{"alarm_id":"alm-burn-01","actor":"alice"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 4. Authorized `GET /api/extended-snapshot` returns firing alarm, Perses dashboard, and signed changelog
    let (status, _, ext_body) = send_req(
        addr,
        Method::GET,
        "/api/extended-snapshot",
        Some(token),
        None,
        Bytes::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ext: ConsoleExtendedSnapshot =
        serde_json::from_str(&ext_body).expect("parse ConsoleExtendedSnapshot");
    assert_eq!(ext.snapshot.project_name, "payments-core");
    assert_eq!(ext.active_alarms.len(), 1);
    assert_eq!(ext.active_alarms[0].state, AlarmState::Firing);
    assert_eq!(ext.dashboards.len(), 1);
    assert_eq!(ext.changelog.len(), 1);
    assert_eq!(ext.push_subscriptions_count, 0);

    // 5. Loopback Origin + valid Bearer on `POST /api/actions/ack-alarm` -> acknowledges alarm
    let local_origin = format!("http://{addr}");
    let (status, _, ack_body) = send_req(
        addr,
        Method::POST,
        "/api/actions/ack-alarm",
        Some(token),
        Some(&local_origin),
        Bytes::from(
            serde_json::to_vec(&AckAlarmRequest {
                alarm_id: "alm-burn-01".to_string(),
                actor: "sre-alice".to_string(),
            })
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ack_json: Value = serde_json::from_str(&ack_body).unwrap();
    assert_eq!(ack_json["acknowledged"], true);
    assert_eq!(ack_json["alarm"]["state"], "acknowledged");
    assert_eq!(ack_json["alarm"]["acknowledged_by"], "sre-alice");

    // 6. `POST /api/actions/approve-pr` -> records human PR approval
    let (status, _, pr_body) = send_req(
        addr,
        Method::POST,
        "/api/actions/approve-pr",
        Some(token),
        Some(&local_origin),
        Bytes::from(
            serde_json::to_vec(&ApprovePrRequest {
                repo: "acme/payments".to_string(),
                pr_number: 42,
                commit_sha: "c0ffee42".to_string(),
                actor: "staff-reviewer".to_string(),
                approved: true,
            })
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let pr_json: Value = serde_json::from_str(&pr_body).unwrap();
    assert_eq!(pr_json["recorded"], true);
    assert_eq!(pr_json["approved"], true);
    assert_eq!(pr_json["detail"]["total_recorded_approvals"], 1);

    // 7. `POST /api/actions/destroy-fork` -> destroys fork
    let (status, _, fk_body) = send_req(
        addr,
        Method::POST,
        "/api/actions/destroy-fork",
        Some(token),
        Some(&local_origin),
        Bytes::from(
            serde_json::to_vec(&DestroyForkRequest {
                fork_id: "fork-s6-1".to_string(),
            })
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let fk_json: Value = serde_json::from_str(&fk_body).unwrap();
    assert_eq!(fk_json["removed"], true);

    // 8. `POST /api/push/subscribe` -> registers PWA Web Push subscription & updates snapshot count
    let (status, _, sub_body) = send_req(
        addr,
        Method::POST,
        "/api/push/subscribe",
        Some(token),
        Some(&local_origin),
        Bytes::from(
            serde_json::to_vec(&PushSubscriptionRequest {
                endpoint: "local-push://browser-1".to_string(),
                p256dh: "BNcRdreALRFXTkOOUHK1EtK2wtaz5Ry4YfYCA_0QTpQtUbVlUls0VJXg7A8u-Ts1XbjhazAkj7I99e8QcYP7DkM".to_string(),
                auth: "tBHItJI5svbpez7KI4CCXg".to_string(),
            })
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let sub_json: Value = serde_json::from_str(&sub_body).unwrap();
    assert_eq!(sub_json["subscribed"], true);
    assert_eq!(sub_json["push_subscriptions_count"], 1);

    // Re-fetch extended snapshot to confirm all state mutations persisted
    let (status, _, ext_after_body) = send_req(
        addr,
        Method::GET,
        "/api/extended-snapshot",
        Some(token),
        None,
        Bytes::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ext_after: ConsoleExtendedSnapshot = serde_json::from_str(&ext_after_body).unwrap();
    assert_eq!(ext_after.active_alarms[0].state, AlarmState::Acknowledged);
    assert!(ext_after.snapshot.active_forks.is_empty());
    assert_eq!(ext_after.push_subscriptions_count, 1);

    // 9. Oversized (> 16 MiB) POST body rejected with 413 Payload Too Large
    let oversized = Bytes::from(vec![b'a'; 16 * 1024 * 1024 + 512]);
    let (status, _, _) = send_req(
        addr,
        Method::POST,
        "/api/push/subscribe",
        Some(token),
        Some(&local_origin),
        oversized,
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

    server.shutdown().await;
}

#[test]
fn tui_headless_renders_alarm_firing_banner_only_when_firing() {
    let snap = DashboardSnapshot {
        project_name: "payments-core".to_string(),
        approval_mode: ApprovalMode::Ask,
        cloud: Some(CloudProvider::Aws),
        public_key_hex: "11".repeat(32),
        active_forks: Vec::new(),
        recent_runs: Vec::new(),
        recent_receipts: Vec::new(),
        recent_incidents: Vec::new(),
        queued_jobs: Vec::new(),
    };

    let mut alarm = ActiveAlarm {
        alarm_id: "alm-tui-99".to_string(),
        rule_id: "payments-slo".to_string(),
        service: "payments-api".to_string(),
        severity: RiskLevel::Critical,
        state: AlarmState::Firing,
        title: "5xx rate above SLO budget".to_string(),
        summary: "error_rate=6.2%".to_string(),
        error_rate: 0.062,
        p99_ms: 520.0,
        failing_route: Some("/v1/pay".to_string()),
        triggered_at_utc: "2026-11-28T02:00:00Z".to_string(),
        acknowledged_by: None,
        acknowledged_at_utc: None,
        escalation_level: 0,
        assigned_oncall: Some("oncall-eng".to_string()),
    };

    // Firing -> top banner contains `[ALARM FIRING]`, service, and alarm_id
    let frame_firing = render_snapshot_with_alarms_headless(
        &snap,
        std::slice::from_ref(&alarm),
        TuiTab::Overview,
        140,
        30,
    )
    .expect("render with firing alarm");
    assert!(frame_firing.contains("[ALARM FIRING]"));
    assert!(frame_firing.contains("payments-api"));
    assert!(frame_firing.contains("alm-tui-99"));

    // Acknowledged -> `[ALARM FIRING]` banner disappears
    alarm.state = AlarmState::Acknowledged;
    let frame_acked = render_snapshot_with_alarms_headless(
        &snap,
        std::slice::from_ref(&alarm),
        TuiTab::Overview,
        140,
        30,
    )
    .expect("render with acked alarm");
    assert!(!frame_acked.contains("[ALARM FIRING]"));
    assert!(frame_acked.contains("payments-core"));
}

#[tokio::test]
async fn interactive_ui_with_options_refuses_missing_or_blank_token() {
    use fw_ui::{start_interactive_ui_server_with_options, VapidKeyPair};

    let handler = Arc::new(MockInteractiveConsole::new());
    let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();

    let no_tok = start_interactive_ui_server_with_options(
        bind,
        Arc::clone(&handler) as Arc<dyn InteractiveConsoleHandler>,
        None,
        VapidKeyPair::generate(),
        false,
    )
    .await;
    assert!(
        no_tok.is_err(),
        "missing bearer token without allow_insecure_no_auth must fail"
    );

    let blank_tok = start_interactive_ui_server_with_options(
        bind,
        Arc::clone(&handler) as Arc<dyn InteractiveConsoleHandler>,
        Some("   \t  ".to_string()),
        VapidKeyPair::generate(),
        true,
    )
    .await;
    assert!(
        blank_tok.is_err(),
        "whitespace-only bearer token must always fail"
    );

    let public_unauth = start_interactive_ui_server_with_options(
        "0.0.0.0:0".parse().unwrap(),
        Arc::clone(&handler) as Arc<dyn InteractiveConsoleHandler>,
        None,
        VapidKeyPair::generate(),
        true,
    )
    .await;
    assert!(
        public_unauth.is_err(),
        "allow_insecure_no_auth must be refused on non-loopback bind addresses"
    );
}

#[tokio::test]
async fn interactive_ui_loopback_unauth_blocks_dns_rebinding_host_header() {
    use fw_ui::{start_interactive_ui_server_with_options, VapidKeyPair};

    let handler = Arc::new(MockInteractiveConsole::new());
    let handle = start_interactive_ui_server_with_options(
        "127.0.0.1:0".parse().unwrap(),
        Arc::clone(&handler) as Arc<dyn InteractiveConsoleHandler>,
        None,
        VapidKeyPair::generate(),
        true,
    )
    .await
    .expect("start loopback unauth UI server");

    let addr = handle.local_addr();
    let client = Client::builder(TokioExecutor::new()).build_http();

    let evil_req = Request::builder()
        .method(Method::GET)
        .uri(format!("http://{addr}/api/snapshot"))
        .header(header::HOST, format!("evil.attacker.test:{}", addr.port()))
        .body(Full::new(Bytes::new()))
        .unwrap();
    let evil_resp = client.request(evil_req).await.expect("send evil host req");
    assert_eq!(
        evil_resp.status(),
        StatusCode::FORBIDDEN,
        "DNS-rebinding Host header must be rejected on unauthenticated loopback UI"
    );

    let ok_req = Request::builder()
        .method(Method::GET)
        .uri(format!("http://{addr}/api/snapshot"))
        .header(header::HOST, format!("127.0.0.1:{}", addr.port()))
        .body(Full::new(Bytes::new()))
        .unwrap();
    let ok_resp = client
        .request(ok_req)
        .await
        .expect("send loopback host req");
    assert_eq!(ok_resp.status(), StatusCode::OK);

    handle.shutdown().await;
}
