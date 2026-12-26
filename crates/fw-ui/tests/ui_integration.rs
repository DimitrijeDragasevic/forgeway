use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use crossterm::event::KeyCode;
use fw_protocol::{
    AlertSource, ApprovalMode, CloudProvider, ControlJob, DashboardSnapshot, DsseEnvelope,
    DsseSignature, ForkHandle, GateAction, GateDecision, IncidentAlert, IncidentReport,
    IncidentReproStatus, JobKind, JobStatus, MaskingReport, ProofRunSummary, ProtocolError,
    RiskLevel, SignedAuditReceipt, StorageBackendKind,
};
use fw_ui::tui::{draw_dashboard, render_snapshot_headless, TuiApp, TuiTab, KEYBINDING_HINTS};
use fw_ui::web::{
    start_ui_server, SnapshotProvider, CONTENT_SECURITY_POLICY, ICON_SVG, INDEX_HTML,
    MANIFEST_JSON, SERVICE_WORKER_JS,
};
use fw_ui::UiError;
use http::{Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use ratatui::backend::TestBackend;
use ratatui::Terminal;

fn sample_snapshot() -> DashboardSnapshot {
    let decision_pass = GateDecision {
        effective_mode: ApprovalMode::Ask,
        computed_risk: RiskLevel::Low,
        checks_passed: true,
        distinct_approver_satisfied: true,
        action: GateAction::AutoMergeAllowed,
        reasons: vec!["All Tri-Fork and browser checks passed with Low risk".to_string()],
    };

    let decision_block = GateDecision {
        effective_mode: ApprovalMode::Ask,
        computed_risk: RiskLevel::High,
        checks_passed: false,
        distinct_approver_satisfied: false,
        action: GateAction::BlockedFailedChecks,
        reasons: vec!["Candidate 5xx count increased on /v1/charge".to_string()],
    };

    DashboardSnapshot {
        project_name: "checkout-platform".to_string(),
        approval_mode: ApprovalMode::Ask,
        cloud: Some(CloudProvider::Aws),
        public_key_hex: "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90"
            .to_string(),
        active_forks: vec![
            ForkHandle {
                fork_id: "fork-pr-42".to_string(),
                created_at_utc: "2026-11-27T16:00:00Z".to_string(),
                source_dir: "/var/lib/forgeway/golden/main".to_string(),
                fork_dir: "/var/lib/forgeway/forks/fork-pr-42".to_string(),
                backend_used: StorageBackendKind::ApfsClone,
                duration_ms: 18,
                physical_delta_bytes: 65_536,
                logical_bytes: 1_073_741_824,
                db_port: Some(15432),
                virtual_time_offset_sec: 0,
                network_sealed: true,
                egress_stub_endpoint: Some("127.0.0.1:19080".to_string()),
                masking: Some(MaskingReport {
                    files_scanned: 12,
                    fields_masked: 48,
                    secrets_scrubbed: 3,
                    seeded_accounts: vec!["alice@example.test".to_string()],
                }),
            },
            ForkHandle {
                fork_id: "fork-inc-7".to_string(),
                created_at_utc: "2026-11-27T16:05:00Z".to_string(),
                source_dir: "/var/lib/forgeway/golden/pre-inc-7".to_string(),
                fork_dir: "/var/lib/forgeway/forks/fork-inc-7".to_string(),
                backend_used: StorageBackendKind::Btrfs,
                duration_ms: 11,
                physical_delta_bytes: 131_072,
                logical_bytes: 2_147_483_648,
                db_port: Some(15433),
                virtual_time_offset_sec: -300,
                network_sealed: true,
                egress_stub_endpoint: None,
                masking: None,
            },
            ForkHandle {
                fork_id: "fork-zfs-9".to_string(),
                created_at_utc: "2026-11-27T16:08:00Z".to_string(),
                source_dir: "/tank/golden".to_string(),
                fork_dir: "/tank/forks/fork-zfs-9".to_string(),
                backend_used: StorageBackendKind::Zfs,
                duration_ms: 9,
                physical_delta_bytes: 4096,
                logical_bytes: 536_870_912,
                db_port: None,
                virtual_time_offset_sec: 0,
                network_sealed: true,
                egress_stub_endpoint: None,
                masking: None,
            },
        ],
        recent_runs: vec![
            ProofRunSummary {
                run_id: "run-101".to_string(),
                created_at_utc: "2026-11-27T16:10:00Z".to_string(),
                repo: "acme/checkout".to_string(),
                pr_number: Some(42),
                candidate_commit: "9f8e7d6c5b4a3210fedcba98".to_string(),
                decision: decision_pass.clone(),
                receipt_id: Some("rcpt-001".to_string()),
                tri_fork_p99_delta_ms: None,
                browser_diff_pixels: None,
            },
            ProofRunSummary {
                run_id: "run-102".to_string(),
                created_at_utc: "2026-11-27T16:12:00Z".to_string(),
                repo: "acme/checkout".to_string(),
                pr_number: Some(43),
                candidate_commit: "1234567890abcdef12345678".to_string(),
                decision: decision_block,
                receipt_id: None,
                tri_fork_p99_delta_ms: None,
                browser_diff_pixels: None,
            },
        ],
        recent_receipts: vec![SignedAuditReceipt {
            receipt_id: "rcpt-001".to_string(),
            created_at_utc: "2026-11-27T16:10:02Z".to_string(),
            statement_sha256: "deadbeefcafebabe00112233445566778899aabbccddeeff0011223344556677"
                .to_string(),
            compliance_controls: vec!["SOC2-CC8.1".to_string(), "ISO27001-A.8.32".to_string()],
            decision: decision_pass,
            envelope: DsseEnvelope {
                payload_type: "application/vnd.in-toto+json".to_string(),
                payload_base64: "eyJfdHlwZSI6Imh0dHBzOi8vaW4tdG90by5pby9TdGF0ZW1lbnQvdjEifQ=="
                    .to_string(),
                signatures: vec![DsseSignature {
                    keyid: "a1b2c3d4e5f60718".to_string(),
                    sig_base64: "c2lnbmF0dXJl".to_string(),
                }],
            },
        }],
        recent_incidents: vec![
            IncidentReport {
                incident_id: "inc-500".to_string(),
                alert: IncidentAlert {
                    incident_id: "inc-500".to_string(),
                    source: AlertSource::PagerDuty,
                    service: "checkout-api".to_string(),
                    title: "Elevated 5xx on POST /v1/charge".to_string(),
                    triggered_at_utc: "2026-11-27T15:55:00Z".to_string(),
                    failing_route: Some("/v1/charge".to_string()),
                    error_rate_pct: Some(18.5),
                    metadata: BTreeMap::new(),
                },
                selected_snapshot_id: Some("snap-golden-01".to_string()),
                repro_fork_id: Some("fork-inc-7".to_string()),
                status: IncidentReproStatus::FixProven,
                failing_exchange_ids: vec!["ex-1".to_string(), "ex-2".to_string()],
                before_5xx_count: 14,
                after_5xx_count: Some(0),
                proven_fix_commit: Some("fix9988776655".to_string()),
                receipt_id: Some("rcpt-001".to_string()),
                pr_title: Some("fix(checkout): guard null currency code".to_string()),
                pr_body_markdown: None,
            },
            IncidentReport {
                incident_id: "inc-501".to_string(),
                alert: IncidentAlert {
                    incident_id: "inc-501".to_string(),
                    source: AlertSource::OpenTelemetry,
                    service: "ledger-worker".to_string(),
                    title: "Deadlock detected in settlement batch".to_string(),
                    triggered_at_utc: "2026-11-27T16:14:00Z".to_string(),
                    failing_route: None,
                    error_rate_pct: Some(4.2),
                    metadata: BTreeMap::new(),
                },
                selected_snapshot_id: Some("snap-golden-02".to_string()),
                repro_fork_id: Some("fork-zfs-9".to_string()),
                status: IncidentReproStatus::Reproduced,
                failing_exchange_ids: vec!["ex-9".to_string()],
                before_5xx_count: 9,
                after_5xx_count: None,
                proven_fix_commit: None,
                receipt_id: None,
                pr_title: None,
                pr_body_markdown: None,
            },
        ],
        queued_jobs: vec![ControlJob {
            job_id: "job-901".to_string(),
            kind: JobKind::PrProof,
            status: JobStatus::Running,
            repo: "acme/checkout".to_string(),
            pr_number: Some(44),
            commit_sha: "abcdef0123456789abcdef01".to_string(),
            payload_json: "{}".to_string(),
            worker_id: Some("worker-local-1".to_string()),
            created_at_utc: "2026-11-27T16:15:00Z".to_string(),
            updated_at_utc: "2026-11-27T16:15:02Z".to_string(),
            attempts: 1,
            last_error: None,
        }],
    }
}

async fn http_request(
    addr: SocketAddr,
    method: Method,
    path: &str,
) -> (StatusCode, http::HeaderMap, String) {
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();
    let uri: http::Uri = format!("http://{addr}{path}").parse().expect("valid URI");
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .body(Full::new(Bytes::new()))
        .expect("request build");

    let resp = client.request(req).await.expect("HTTP request succeeded");
    let status = resp.status();
    let headers = resp.headers().clone();
    let body_bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect response body")
        .to_bytes();
    let body_text = String::from_utf8(body_bytes.to_vec()).expect("UTF-8 body");
    (status, headers, body_text)
}

#[test]
fn static_embedded_assets_are_strictly_air_gapped_and_xss_safe() {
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
                    "{name} must not contain non-W3C http:// URLs: {snippet}"
                );
            }
        } else {
            assert!(
                !asset.contains("http://"),
                "{name} must not contain external http:// URLs"
            );
        }
        assert!(
            !asset.contains("https://"),
            "{name} must not contain external https:// URLs"
        );
    }

    assert!(
        !INDEX_HTML.contains("innerHTML"),
        "INDEX_HTML must use safe textContent DOM nodes rather than innerHTML"
    );
    assert!(INDEX_HTML.contains("textContent"));
    assert!(INDEX_HTML.contains("/api/snapshot"));
    assert!(INDEX_HTML.contains("/manifest.webmanifest"));
    assert!(INDEX_HTML.contains("/sw.js"));

    let manifest: serde_json::Value =
        serde_json::from_str(MANIFEST_JSON).expect("manifest.webmanifest must be valid JSON");
    assert_eq!(manifest["display"], "standalone");
    assert_eq!(manifest["start_url"], "/");
}

#[tokio::test]
async fn web_console_server_serves_pwa_assets_strict_csp_and_live_snapshot_json() {
    let state = Arc::new(Mutex::new(sample_snapshot()));
    let state_for_provider = Arc::clone(&state);
    let provider: SnapshotProvider = Arc::new(move || {
        let guard = state_for_provider.lock().expect("snapshot mutex");
        Ok(guard.clone())
    });

    let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let handle = start_ui_server(bind, provider)
        .await
        .expect("start_ui_server should bind ephemeral port");
    let addr = handle.local_addr();
    assert_ne!(addr.port(), 0);

    // 1. GET /
    let (status, headers, html) = http_request(addr, Method::GET, "/").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(
        headers
            .get(http::header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some(CONTENT_SECURITY_POLICY)
    );
    assert!(!html.contains("http://") && !html.contains("https://"));
    for expected_tab in ["Changes", "Sandboxes", "Traces"] {
        assert!(
            html.contains(expected_tab),
            "HTML missing tab label {expected_tab}"
        );
    }
    for removed_tab in ["Fleet Overview", "Alarms &amp; Incidents"] {
        assert!(
            !html.contains(removed_tab),
            "HTML still contains removed legacy tab label {removed_tab}"
        );
    }

    // 2. GET /manifest.webmanifest
    let (status, headers, manifest_body) =
        http_request(addr, Method::GET, "/manifest.webmanifest").await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .starts_with("application/manifest+json"));
    assert!(!manifest_body.contains("http://") && !manifest_body.contains("https://"));

    // 3. GET /sw.js
    let (status, headers, sw_body) = http_request(addr, Method::GET, "/sw.js").await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .contains("javascript"));
    assert!(!sw_body.contains("http://") && !sw_body.contains("https://"));
    assert!(
        sw_body.contains("url.pathname.startsWith('/api/')"),
        "service worker must explicitly bypass /api/* responses"
    );
    for forbidden in [
        "caches.match",
        "cache.put",
        "cache.addAll",
        "event.respondWith",
    ] {
        assert!(
            !sw_body.contains(forbidden),
            "service worker must be strictly network-only (found `{forbidden}`)"
        );
    }
    assert!(
        sw_body.contains("caches.delete"),
        "service worker must purge legacy offline caches on activate"
    );

    // 4. GET /icon.svg
    let (status, headers, icon_body) = http_request(addr, Method::GET, "/icon.svg").await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .starts_with("image/svg+xml"));
    assert!(icon_body.contains("<svg"));
    assert!(!icon_body.contains("https://"));
    for (idx, _) in icon_body.match_indices("http://") {
        let snippet = &icon_body[idx..(idx + 28).min(icon_body.len())];
        assert!(
            snippet.starts_with("http://www.w3.org/"),
            "/icon.svg contains non-W3C http:// URL: {snippet}"
        );
    }

    // 5. GET /healthz
    let (status, _headers, health_body) = http_request(addr, Method::GET, "/healthz").await;
    assert_eq!(status, StatusCode::OK);
    let health_json: serde_json::Value = serde_json::from_str(&health_body).unwrap();
    assert_eq!(health_json["status"], "ok");

    // 6. GET /api/snapshot
    let (status, headers, snap_body) = http_request(addr, Method::GET, "/api/snapshot").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/json")
    );
    assert!(!snap_body.contains("http://") && !snap_body.contains("https://"));
    let decoded: DashboardSnapshot =
        serde_json::from_str(&snap_body).expect("deserialize DashboardSnapshot");
    assert_eq!(decoded.project_name, "checkout-platform");
    assert_eq!(decoded.approval_mode, ApprovalMode::Ask);
    assert_eq!(decoded.cloud, Some(CloudProvider::Aws));
    assert_eq!(decoded.active_forks.len(), 3);
    assert_eq!(decoded.recent_runs.len(), 2);
    assert_eq!(decoded.recent_incidents.len(), 2);
    assert_eq!(decoded.recent_receipts.len(), 1);
    assert_eq!(decoded.queued_jobs.len(), 1);
    assert_eq!(
        decoded.recent_receipts[0].compliance_controls,
        vec!["SOC2-CC8.1".to_string(), "ISO27001-A.8.32".to_string()]
    );

    // Mutate snapshot state and confirm live refresh reflects changes immediately.
    {
        let mut guard = state.lock().unwrap();
        guard.project_name = "checkout-platform-v2".to_string();
        guard.active_forks.clear();
    }
    let (status, _, updated_body) = http_request(addr, Method::GET, "/api/snapshot").await;
    assert_eq!(status, StatusCode::OK);
    let updated: DashboardSnapshot = serde_json::from_str(&updated_body).unwrap();
    assert_eq!(updated.project_name, "checkout-platform-v2");
    assert!(updated.active_forks.is_empty());

    // 7. Method not allowed & 404 handling
    let (status, headers, _) = http_request(addr, Method::POST, "/api/snapshot").await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(
        headers
            .get(http::header::ALLOW)
            .and_then(|v| v.to_str().ok()),
        Some("GET")
    );

    let (status, _, _) = http_request(addr, Method::GET, "/nonexistent").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    handle.shutdown().await;
}

#[tokio::test]
async fn web_console_snapshot_error_returns_500_json() {
    let provider: SnapshotProvider =
        Arc::new(|| Err(ProtocolError::Operation("sqlite busy".to_string())));
    let handle = start_ui_server("127.0.0.1:0".parse().unwrap(), provider)
        .await
        .expect("bind");
    let addr = handle.local_addr();

    let (status, _, body) = http_request(addr, Method::GET, "/api/snapshot").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let val: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(val["error"]
        .as_str()
        .unwrap_or_default()
        .contains("sqlite busy"));

    handle.shutdown().await;
}

#[test]
fn tui_app_keyboard_navigation_cycles_all_five_tabs_and_rows() {
    let snap = sample_snapshot();
    let mut app = TuiApp::new();
    assert_eq!(app.tab, TuiTab::Overview);
    assert_eq!(app.selected, 0);
    assert!(!app.should_quit);

    // Cycle forward across all 5 tabs with Tab.
    let expected_forward = [
        TuiTab::Forks,
        TuiTab::Runs,
        TuiTab::Incidents,
        TuiTab::Receipts,
        TuiTab::Overview,
    ];
    for expected in expected_forward {
        app.selected = 2;
        let len = app.current_list_len(&snap);
        app.handle_key_code(KeyCode::Tab, len);
        assert_eq!(app.tab, expected);
        assert_eq!(app.selected, 0, "switching tabs must reset selected row");
    }

    // Cycle backward across all 5 tabs with BackTab.
    let expected_backward = [
        TuiTab::Receipts,
        TuiTab::Incidents,
        TuiTab::Runs,
        TuiTab::Forks,
        TuiTab::Overview,
    ];
    for expected in expected_backward {
        let len = app.current_list_len(&snap);
        app.handle_key_code(KeyCode::BackTab, len);
        assert_eq!(app.tab, expected);
        assert_eq!(app.selected, 0);
    }

    // Row navigation on Forks tab (3 items) using j/k and Down/Up with wrap-around.
    app.handle_key_code(KeyCode::Tab, app.current_list_len(&snap));
    assert_eq!(app.tab, TuiTab::Forks);
    let forks_len = app.current_list_len(&snap);
    assert_eq!(forks_len, 3);

    app.handle_key_code(KeyCode::Char('j'), forks_len);
    assert_eq!(app.selected, 1);
    app.handle_key_code(KeyCode::Down, forks_len);
    assert_eq!(app.selected, 2);
    app.handle_key_code(KeyCode::Char('j'), forks_len);
    assert_eq!(app.selected, 0, "next_row should wrap back to 0");

    app.handle_key_code(KeyCode::Up, forks_len);
    assert_eq!(app.selected, 2, "prev_row from 0 should wrap to len - 1");
    app.handle_key_code(KeyCode::Char('k'), forks_len);
    assert_eq!(app.selected, 1);

    // Empty list navigation stays safely at 0.
    app.next_row(0);
    assert_eq!(app.selected, 0);
    app.prev_row(0);
    assert_eq!(app.selected, 0);

    // Refresh clamping when list shrinks.
    app.selected = 9;
    app.handle_key_code(KeyCode::Char('r'), 2);
    assert_eq!(app.selected, 1);

    // Quit handling via q and Esc.
    app.handle_key_code(KeyCode::Char('q'), forks_len);
    assert!(app.should_quit);

    let mut app2 = TuiApp::default();
    app2.handle_key_code(KeyCode::Esc, 0);
    assert!(app2.should_quit);
}

#[test]
fn render_snapshot_headless_renders_deterministic_frames_across_all_five_tabs() {
    let snap = sample_snapshot();

    // 1. Overview tab
    let overview_a = render_snapshot_headless(&snap, TuiTab::Overview, 130, 28)
        .expect("headless overview render");
    let overview_b = render_snapshot_headless(&snap, TuiTab::Overview, 130, 28)
        .expect("second headless overview render");
    assert_eq!(
        overview_a, overview_b,
        "headless rendering must be deterministic"
    );
    assert!(overview_a.contains("checkout-platform"));
    assert!(overview_a.contains("Ask"));
    assert!(overview_a.contains("aws"));
    assert!(overview_a.contains("Active Forks: 3"));
    assert!(overview_a.contains("Proof Runs: 2"));
    assert!(overview_a.contains("Incidents: 2"));
    assert!(overview_a.contains("Queued Jobs: 1"));
    assert!(overview_a.contains("job-901"));
    assert!(overview_a.contains(KEYBINDING_HINTS));

    // 2. Forks tab
    let forks_frame =
        render_snapshot_headless(&snap, TuiTab::Forks, 130, 28).expect("headless forks render");
    assert!(forks_frame.contains("fork-pr-42"));
    assert!(forks_frame.contains("fork-inc-7"));
    assert!(forks_frame.contains("fork-zfs-9"));
    assert!(forks_frame.contains("ApfsClone"));
    assert!(forks_frame.contains("Btrfs"));
    assert!(forks_frame.contains("Zfs"));
    assert!(forks_frame.contains("SEALED"));

    // 3. Runs tab
    let runs_frame =
        render_snapshot_headless(&snap, TuiTab::Runs, 130, 28).expect("headless runs render");
    assert!(runs_frame.contains("run-101"));
    assert!(runs_frame.contains("run-102"));
    assert!(runs_frame.contains("acme/checkout#42"));
    assert!(runs_frame.contains("AutoMergeAllowed"));
    assert!(runs_frame.contains("BlockedFailedChecks"));

    // 4. Incidents tab
    let incidents_frame = render_snapshot_headless(&snap, TuiTab::Incidents, 130, 28)
        .expect("headless incidents render");
    assert!(incidents_frame.contains("inc-500"));
    assert!(incidents_frame.contains("inc-501"));
    assert!(incidents_frame.contains("PagerDuty"));
    assert!(incidents_frame.contains("OpenTelemetry"));
    assert!(incidents_frame.contains("snap-golden-01"));
    assert!(incidents_frame.contains("14 -> 0"));
    assert!(incidents_frame.contains("9 -> ?"));
    assert!(incidents_frame.contains("FixProven"));
    assert!(incidents_frame.contains("Reproduced"));

    // 5. Receipts tab
    let receipts_frame = render_snapshot_headless(&snap, TuiTab::Receipts, 130, 28)
        .expect("headless receipts render");
    assert!(receipts_frame.contains("rcpt-001"));
    assert!(receipts_frame.contains("deadbeefcafebabe00112233"));
    assert!(receipts_frame.contains("SOC2-CC8.1, ISO27001-A.8.32"));
    assert!(receipts_frame.contains("AutoMergeAllowed"));
}

#[test]
fn render_snapshot_headless_handles_empty_snapshot_and_rejects_zero_dimensions() {
    let empty = DashboardSnapshot {
        project_name: "empty-proj".to_string(),
        approval_mode: ApprovalMode::Shadow,
        cloud: None,
        public_key_hex: "00".repeat(32),
        active_forks: Vec::new(),
        recent_runs: Vec::new(),
        recent_receipts: Vec::new(),
        recent_incidents: Vec::new(),
        queued_jobs: Vec::new(),
    };

    for tab in TuiTab::ALL {
        let rendered = render_snapshot_headless(&empty, tab, 100, 24)
            .expect("empty snapshot should render cleanly");
        assert!(rendered.contains("empty-proj"));
    }

    assert!(render_snapshot_headless(&empty, TuiTab::Overview, 0, 24).is_err());
    assert!(render_snapshot_headless(&empty, TuiTab::Overview, 80, 0).is_err());

    // Also exercise draw_dashboard directly with a non-zero selected row.
    let backend = TestBackend::new(100, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let mut app = TuiApp::new();
    app.tab = TuiTab::Forks;
    app.selected = 1;
    terminal
        .draw(|frame| draw_dashboard(frame, &sample_snapshot(), &app))
        .expect("direct draw_dashboard");
}

#[test]
fn ui_error_converts_into_protocol_error() {
    let proto_from_terminal: ProtocolError = UiError::Terminal("bad tty".to_string()).into();
    assert!(matches!(proto_from_terminal, ProtocolError::Operation(_)));

    let inner = ProtocolError::InvalidConfig("missing name".to_string());
    let roundtrip: ProtocolError = UiError::Protocol(inner).into();
    assert!(matches!(roundtrip, ProtocolError::InvalidConfig(_)));
}
