//! Property-based (`proptest`) and differential tests for `fw-ui`:
//! 1. `render_snapshot_with_alarms_headless` invariants across arbitrary terminal geometries
//!    `(width: 20..=200, height: 10..=60)`, all 5 `TuiTab` variants, and arbitrary state counts.
//! 2. `DashboardSnapshot` and `ConsoleExtendedSnapshot` JSON serialization round-trips.
//! 3. Web console HTTP security header & Bearer auth / CSRF invariants across arbitrary SPA
//!    paths, static assets, and API endpoints.
//! 4. Differential test verifying live `start_interactive_ui_server_with_vapid` `/api/snapshot`
//!    and `/api/extended-snapshot` JSON payloads match direct `InteractiveConsoleHandler` output
//!    field-for-field across forks, alarms, runs, receipts, changelog entries, and approvals.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use fw_gate::{sign_changelog_entry, ChangeLogRecordInput, ReceiptSigner, SignedChangeLogEntry};
use fw_protocol::{
    AlertSource, ApprovalConfig, ApprovalMode, BrowserPolicyConfig, CloudProvider, ControlJob,
    DashboardSnapshot, DsseEnvelope, DsseSignature, ForgewayConfig, ForkHandle, ForkPolicyConfig,
    GateAction, GateDecision, IncidentAlert, IncidentReport, IncidentReproStatus, JobKind,
    JobStatus, MaskingReport, ProjectConfig, ProofRunSummary, ProtocolError, ReplayPolicyConfig,
    RiskLevel, SignedAuditReceipt, StorageBackendKind,
};
use fw_telemetry::{generate_service_observability, ActiveAlarm, AlarmState, PersesDashboardSpec};
use fw_ui::{
    render_snapshot_with_alarms_headless, start_interactive_ui_server_with_vapid, AckAlarmRequest,
    ApprovePrRequest, ConsoleDistAssets, ConsoleExtendedSnapshot, DestroyForkRequest,
    InteractiveConsoleHandler, PushSubscriptionRequest, SubscriberPushKeys, TuiTab, VapidKeyPair,
    CONTENT_SECURITY_POLICY,
};
use http::{header, HeaderMap, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use proptest::prelude::*;
use serde_json::{json, Value};

// ---------------------------------------------------------------------------
// Proptest Strategies
// ---------------------------------------------------------------------------

fn arb_identifier(prefix: &'static str) -> impl Strategy<Value = String> {
    "[a-z0-9][a-z0-9_-]{1,14}".prop_map(move |s| format!("{prefix}-{s}"))
}

fn arb_hex_string(len: usize) -> impl Strategy<Value = String> {
    proptest::collection::vec(prop::sample::select(b"0123456789abcdef".to_vec()), len)
        .prop_map(|bytes| String::from_utf8(bytes).expect("ascii hex"))
}

fn arb_approval_mode() -> impl Strategy<Value = ApprovalMode> {
    prop_oneof![
        Just(ApprovalMode::Shadow),
        Just(ApprovalMode::Ask),
        Just(ApprovalMode::Auto),
        Just(ApprovalMode::Propose),
    ]
}

fn arb_cloud_provider() -> impl Strategy<Value = Option<CloudProvider>> {
    prop_oneof![
        Just(None),
        Just(Some(CloudProvider::Aws)),
        Just(Some(CloudProvider::Gcp)),
        Just(Some(CloudProvider::Azure)),
    ]
}

fn arb_storage_backend() -> impl Strategy<Value = StorageBackendKind> {
    prop_oneof![
        Just(StorageBackendKind::Btrfs),
        Just(StorageBackendKind::Zfs),
        Just(StorageBackendKind::ApfsClone),
        Just(StorageBackendKind::XfsReflink),
        Just(StorageBackendKind::HardlinkCopy),
    ]
}

fn arb_risk_level() -> impl Strategy<Value = RiskLevel> {
    prop_oneof![
        Just(RiskLevel::Low),
        Just(RiskLevel::Medium),
        Just(RiskLevel::High),
        Just(RiskLevel::Critical),
    ]
}

fn arb_gate_action() -> impl Strategy<Value = GateAction> {
    prop_oneof![
        Just(GateAction::ShadowReportOnly),
        Just(GateAction::ProposeOnly),
        Just(GateAction::AwaitHumanApproval),
        Just(GateAction::AutoMergeAllowed),
        Just(GateAction::BlockedFailedChecks),
        Just(GateAction::BlockedSelfApproval),
    ]
}

fn arb_alert_source() -> impl Strategy<Value = AlertSource> {
    prop_oneof![
        Just(AlertSource::PagerDuty),
        Just(AlertSource::Datadog),
        Just(AlertSource::OpenTelemetry),
        Just(AlertSource::Generic),
    ]
}

fn arb_repro_status() -> impl Strategy<Value = IncidentReproStatus> {
    prop_oneof![
        Just(IncidentReproStatus::Pending),
        Just(IncidentReproStatus::Reproduced),
        Just(IncidentReproStatus::NotReproduced),
        Just(IncidentReproStatus::FixProven),
        Just(IncidentReproStatus::FixFailed),
    ]
}

fn arb_job_kind() -> impl Strategy<Value = JobKind> {
    prop_oneof![
        Just(JobKind::PrProof),
        Just(JobKind::MergeGroupProof),
        Just(JobKind::IncidentRepro),
    ]
}

fn arb_job_status() -> impl Strategy<Value = JobStatus> {
    prop_oneof![
        Just(JobStatus::Pending),
        Just(JobStatus::Running),
        Just(JobStatus::Succeeded),
        Just(JobStatus::Failed),
    ]
}

fn arb_alarm_state() -> impl Strategy<Value = AlarmState> {
    prop_oneof![
        Just(AlarmState::Firing),
        Just(AlarmState::Acknowledged),
        Just(AlarmState::Resolved),
    ]
}

fn arb_tui_tab() -> impl Strategy<Value = TuiTab> {
    prop_oneof![
        Just(TuiTab::Overview),
        Just(TuiTab::Forks),
        Just(TuiTab::Runs),
        Just(TuiTab::Incidents),
        Just(TuiTab::Receipts),
    ]
}

fn arb_gate_decision() -> impl Strategy<Value = GateDecision> {
    (
        arb_approval_mode(),
        arb_risk_level(),
        any::<bool>(),
        any::<bool>(),
        arb_gate_action(),
        proptest::collection::vec("[a-zA-Z0-9 _.-]{1,24}", 0..=3),
    )
        .prop_map(
            |(
                effective_mode,
                computed_risk,
                checks_passed,
                distinct_approver_satisfied,
                action,
                reasons,
            )| GateDecision {
                effective_mode,
                computed_risk,
                checks_passed,
                distinct_approver_satisfied,
                action,
                reasons,
            },
        )
}

fn arb_fork_handle() -> impl Strategy<Value = ForkHandle> {
    (
        arb_identifier("fork"),
        arb_storage_backend(),
        0u64..=5_000,
        0u64..=10_000_000,
        0u64..=100_000_000,
        proptest::option::of(1024u16..=65535),
        any::<bool>(),
        any::<bool>(),
    )
        .prop_map(
            |(
                fork_id,
                backend_used,
                duration_ms,
                physical_delta_bytes,
                logical_bytes,
                db_port,
                network_sealed,
                with_masking,
            )| ForkHandle {
                fork_dir: format!("/forks/{fork_id}"),
                fork_id,
                created_at_utc: "2026-12-01T00:00:00Z".to_string(),
                source_dir: "/golden".to_string(),
                backend_used,
                duration_ms,
                physical_delta_bytes,
                logical_bytes,
                db_port,
                virtual_time_offset_sec: 0,
                network_sealed,
                egress_stub_endpoint: None,
                masking: with_masking.then(|| MaskingReport {
                    files_scanned: 12,
                    fields_masked: 4,
                    secrets_scrubbed: 2,
                    seeded_accounts: vec!["qa@example.test".to_string()],
                }),
            },
        )
}

fn arb_proof_run() -> impl Strategy<Value = ProofRunSummary> {
    (
        arb_identifier("run"),
        arb_identifier("repo"),
        proptest::option::of(1u64..=9999),
        arb_hex_string(16),
        arb_gate_decision(),
        proptest::option::of(arb_identifier("rcpt")),
    )
        .prop_map(
            |(run_id, repo_name, pr_number, candidate_commit, decision, receipt_id)| {
                ProofRunSummary {
                    run_id,
                    created_at_utc: "2026-12-01T01:00:00Z".to_string(),
                    repo: format!("acme/{repo_name}"),
                    pr_number,
                    candidate_commit,
                    decision,
                    receipt_id,
                    tri_fork_p99_delta_ms: None,
                    browser_diff_pixels: None,
                }
            },
        )
}

fn arb_receipt() -> impl Strategy<Value = SignedAuditReceipt> {
    (
        arb_identifier("rcpt"),
        arb_hex_string(64),
        proptest::collection::vec(
            prop_oneof![
                Just("SOC2-CC6.1".to_string()),
                Just("SOC2-CC7.2".to_string()),
                Just("SOC2-CC8.1".to_string()),
            ],
            0..=3,
        ),
        arb_gate_decision(),
        arb_hex_string(16),
    )
        .prop_map(
            |(receipt_id, statement_sha256, compliance_controls, decision, key_suffix)| {
                SignedAuditReceipt {
                    receipt_id,
                    created_at_utc: "2026-12-01T01:05:00Z".to_string(),
                    statement_sha256,
                    compliance_controls,
                    decision,
                    envelope: DsseEnvelope {
                        payload_type: "application/vnd.in-toto+json".to_string(),
                        payload_base64: "e30=".to_string(),
                        signatures: vec![DsseSignature {
                            keyid: format!("fw-ed25519-{key_suffix}"),
                            sig_base64: "AAAA".to_string(),
                        }],
                    },
                }
            },
        )
}

fn arb_incident() -> impl Strategy<Value = IncidentReport> {
    (
        arb_identifier("inc"),
        arb_alert_source(),
        arb_identifier("svc"),
        arb_repro_status(),
        0usize..=500,
        proptest::option::of(0usize..=50),
        proptest::option::of(arb_identifier("snap")),
        proptest::option::of(arb_identifier("fork")),
        proptest::option::of(arb_hex_string(12)),
    )
        .prop_map(
            |(
                incident_id,
                source,
                service,
                status,
                before_5xx_count,
                after_5xx_count,
                selected_snapshot_id,
                repro_fork_id,
                proven_fix_commit,
            )| IncidentReport {
                incident_id: incident_id.clone(),
                alert: IncidentAlert {
                    incident_id,
                    source,
                    service: service.clone(),
                    title: format!("5xx spike on {service}"),
                    triggered_at_utc: "2026-12-01T02:00:00Z".to_string(),
                    failing_route: Some("POST /v1/checkout".to_string()),
                    error_rate_pct: Some(5.25),
                    metadata: BTreeMap::new(),
                },
                selected_snapshot_id,
                repro_fork_id,
                status,
                failing_exchange_ids: vec!["ex-1".to_string()],
                before_5xx_count,
                after_5xx_count,
                proven_fix_commit,
                receipt_id: None,
                pr_title: None,
                pr_body_markdown: None,
            },
        )
}

fn arb_control_job() -> impl Strategy<Value = ControlJob> {
    (
        arb_identifier("job"),
        arb_job_kind(),
        arb_job_status(),
        arb_identifier("repo"),
        proptest::option::of(1u64..=5000),
        arb_hex_string(16),
        proptest::option::of(arb_identifier("wk")),
        0u32..=10,
    )
        .prop_map(
            |(job_id, kind, status, repo_name, pr_number, commit_sha, worker_id, attempts)| {
                ControlJob {
                    job_id,
                    kind,
                    status,
                    repo: format!("acme/{repo_name}"),
                    pr_number,
                    commit_sha,
                    payload_json: "{}".to_string(),
                    worker_id,
                    created_at_utc: "2026-12-01T03:00:00Z".to_string(),
                    updated_at_utc: "2026-12-01T03:01:00Z".to_string(),
                    attempts,
                    last_error: None,
                }
            },
        )
}

fn arb_active_alarm() -> impl Strategy<Value = ActiveAlarm> {
    (
        arb_identifier("alm"),
        arb_identifier("svc"),
        arb_risk_level(),
        arb_alarm_state(),
        0u32..=1000,
        1u32..=5000,
        0u32..=4,
        proptest::option::of(arb_identifier("sre")),
    )
        .prop_map(
            |(
                alarm_id,
                service,
                severity,
                state,
                err_bps,
                p99_tenths,
                escalation_level,
                assigned_oncall,
            )| {
                let error_rate = f64::from(err_bps) / 10_000.0;
                let p99_ms = f64::from(p99_tenths) / 10.0;
                ActiveAlarm {
                    rule_id: format!("{service}-slo"),
                    alarm_id,
                    service: service.clone(),
                    severity,
                    state,
                    title: format!("SLO breach on {service}"),
                    summary: format!("err={error_rate:.4}, p99={p99_ms:.1}ms"),
                    error_rate,
                    p99_ms,
                    failing_route: Some("GET /v1/items".to_string()),
                    triggered_at_utc: "2026-12-01T04:00:00Z".to_string(),
                    acknowledged_by: (state == AlarmState::Acknowledged)
                        .then(|| "oncall-alice".to_string()),
                    acknowledged_at_utc: (state == AlarmState::Acknowledged)
                        .then(|| "2026-12-01T04:05:00Z".to_string()),
                    escalation_level,
                    assigned_oncall,
                }
            },
        )
}

fn arb_dashboard_snapshot() -> impl Strategy<Value = DashboardSnapshot> {
    (
        "[a-z][a-z0-9-]{2,15}",
        arb_approval_mode(),
        arb_cloud_provider(),
        arb_hex_string(64),
        proptest::collection::vec(arb_fork_handle(), 0..=6),
        proptest::collection::vec(arb_proof_run(), 0..=6),
        proptest::collection::vec(arb_receipt(), 0..=6),
        proptest::collection::vec(arb_incident(), 0..=6),
        proptest::collection::vec(arb_control_job(), 0..=6),
    )
        .prop_map(
            |(
                project_name,
                approval_mode,
                cloud,
                public_key_hex,
                active_forks,
                recent_runs,
                recent_receipts,
                recent_incidents,
                queued_jobs,
            )| DashboardSnapshot {
                project_name,
                approval_mode,
                cloud,
                public_key_hex,
                active_forks,
                recent_runs,
                recent_receipts,
                recent_incidents,
                queued_jobs,
            },
        )
}

fn arb_extended_snapshot() -> impl Strategy<Value = ConsoleExtendedSnapshot> {
    (
        arb_dashboard_snapshot(),
        proptest::collection::vec(arb_active_alarm(), 0..=6),
        0usize..=2,
        0usize..=3,
        0usize..=25,
    )
        .prop_map(
            |(snapshot, active_alarms, dashboard_count, changelog_count, push_count)| {
                let cfg = ForgewayConfig {
                    project: ProjectConfig {
                        name: snapshot.project_name.clone(),
                        default_branch: "main".to_string(),
                        cloud: snapshot.cloud,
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
                let dashboards: Vec<PersesDashboardSpec> = if dashboard_count == 0 {
                    Vec::new()
                } else {
                    let services: Vec<String> = (0..dashboard_count)
                        .map(|idx| format!("svc-{idx}"))
                        .collect();
                    generate_service_observability(&cfg, &services, 0.995, 250.0).dashboards
                };

                let signer = ReceiptSigner::from_seed_bytes([0x55u8; 32]);
                let changelog: Vec<SignedChangeLogEntry> = (0..changelog_count)
                    .map(|idx| {
                        sign_changelog_entry(
                            &signer,
                            ChangeLogRecordInput {
                                repo: format!("acme/{}", snapshot.project_name),
                                pr_number: Some((idx + 1) as u64),
                                commit_sha: format!("deadbeef{idx:04x}"),
                                what_changed: format!("Change #{idx}"),
                                why_changed: "Reliability update".to_string(),
                                checks_ran: vec!["tri-fork".to_string()],
                                ai_council_passed: true,
                                approved_by: "staff-reviewer".to_string(),
                                approval_source: "console".to_string(),
                                gate_action: GateAction::AutoMergeAllowed,
                                receipt_id: Some(format!("rcpt-{idx}")),
                            },
                        )
                        .expect("sign changelog entry")
                    })
                    .collect();

                ConsoleExtendedSnapshot {
                    snapshot,
                    active_alarms,
                    dashboards,
                    changelog,
                    push_subscriptions_count: push_count,
                    feature_profiles: Vec::new(),
                    telemetry_summary: Default::default(),
                    aws_emulator: None,
                    aws_live: None,
                    feature_aggregate: None,
                    fork_topology: None,
                    replay_sessions: Vec::new(),
                    pr_approvals: Vec::new(),
                }
            },
        )
}

// ---------------------------------------------------------------------------
// 1. Property Tests: Headless TUI Rendering Invariants
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 96,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn prop_render_snapshot_with_alarms_headless_invariants(
        width in 20u16..=200u16,
        height in 10u16..=60u16,
        tab in arb_tui_tab(),
        snapshot in arb_dashboard_snapshot(),
        alarms in proptest::collection::vec(arb_active_alarm(), 0..=8),
    ) {
        let rendered = render_snapshot_with_alarms_headless(&snapshot, &alarms, tab, width, height)
            .expect("headless TUI render must never panic or fail for valid dimensions");

        // Exact row count == height (split('\n') preserves trailing empty rows).
        prop_assert_eq!(rendered.split('\n').count(), usize::from(height));

        // Output is always non-empty.
        prop_assert!(!rendered.trim().is_empty());

        // Header badge fits even at narrow width=20.
        prop_assert!(rendered.contains("FORGEWAY"));

        // Header line layout is `" FORGEWAY " (10) + " Project: " (10) + project_name`.
        // Whenever width accommodates the full header prefix + project_name, project_name MUST render.
        if usize::from(width) >= 20 + snapshot.project_name.len() {
            prop_assert!(
                rendered.contains(&snapshot.project_name),
                "expected project_name `{}` in {}x{} {:?} frame:\n{}",
                snapshot.project_name,
                width,
                height,
                tab,
                rendered
            );
        }

        // Firing alarm banner renders whenever any alarm is Firing and width is wide enough.
        let has_firing = alarms.iter().any(|a| a.state == AlarmState::Firing);
        if has_firing && width >= 30 {
            prop_assert!(
                rendered.contains("ALARM FIRING"),
                "expected ALARM FIRING banner in {}x{} frame:\n{}",
                width,
                height,
                rendered
            );
        }
    }

    #[test]
    fn prop_render_snapshot_with_alarms_headless_always_displays_project_name_at_standard_widths(
        width in 48u16..=200u16,
        height in 10u16..=60u16,
        tab in arb_tui_tab(),
        snapshot in arb_dashboard_snapshot(),
        alarms in proptest::collection::vec(arb_active_alarm(), 0..=6),
    ) {
        let rendered = render_snapshot_with_alarms_headless(&snapshot, &alarms, tab, width, height)
            .expect("headless TUI render must succeed");

        prop_assert_eq!(rendered.split('\n').count(), usize::from(height));
        prop_assert!(!rendered.trim().is_empty());
        prop_assert!(
            rendered.contains(&snapshot.project_name),
            "project_name `{}` missing on {:?} at {}x{}",
            snapshot.project_name,
            tab,
            width,
            height
        );
    }
}

// ---------------------------------------------------------------------------
// 2. Property Tests: DashboardSnapshot & ConsoleExtendedSnapshot JSON Round-Trip
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 96,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn prop_dashboard_and_extended_snapshot_json_roundtrip(
        extended in arb_extended_snapshot(),
    ) {
        // DashboardSnapshot round-trip
        let dash_json = serde_json::to_string(&extended.snapshot).expect("serialize DashboardSnapshot");
        let dash_decoded: DashboardSnapshot =
            serde_json::from_str(&dash_json).expect("deserialize DashboardSnapshot");
        let dash_val_before = serde_json::to_value(&extended.snapshot).expect("value before");
        let dash_val_after = serde_json::to_value(&dash_decoded).expect("value after");
        prop_assert_eq!(dash_val_before, dash_val_after);

        // ConsoleExtendedSnapshot round-trip
        let ext_json = serde_json::to_string(&extended).expect("serialize ConsoleExtendedSnapshot");
        let ext_decoded: ConsoleExtendedSnapshot =
            serde_json::from_str(&ext_json).expect("deserialize ConsoleExtendedSnapshot");
        let ext_val_before = serde_json::to_value(&extended).expect("extended value before");
        let ext_val_after = serde_json::to_value(&ext_decoded).expect("extended value after");
        prop_assert_eq!(ext_val_before, ext_val_after);
    }
}

// ---------------------------------------------------------------------------
// 3. Property Tests: Web Console HTTP Security Header & Bearer Auth Invariants
// ---------------------------------------------------------------------------

struct LiveTestConsoleState {
    extended: ConsoleExtendedSnapshot,
    approvals: Vec<ApprovePrRequest>,
}

struct LiveTestConsoleHandler {
    state: Mutex<LiveTestConsoleState>,
}

impl LiveTestConsoleHandler {
    fn new(extended: ConsoleExtendedSnapshot) -> Self {
        Self {
            state: Mutex::new(LiveTestConsoleState {
                extended,
                approvals: Vec::new(),
            }),
        }
    }
}

impl InteractiveConsoleHandler for LiveTestConsoleHandler {
    fn extended_snapshot(&self) -> Result<ConsoleExtendedSnapshot, ProtocolError> {
        let guard = self.state.lock().unwrap();
        Ok(guard.extended.clone())
    }

    fn ack_alarm(&self, req: AckAlarmRequest) -> Result<ActiveAlarm, ProtocolError> {
        let mut guard = self.state.lock().unwrap();
        let alarm = guard
            .extended
            .active_alarms
            .iter_mut()
            .find(|a| a.alarm_id == req.alarm_id)
            .ok_or_else(|| ProtocolError::Operation(format!("unknown alarm {}", req.alarm_id)))?;
        alarm.state = AlarmState::Acknowledged;
        alarm.acknowledged_by = Some(req.actor);
        alarm.acknowledged_at_utc = Some("2026-12-01T05:00:00Z".to_string());
        Ok(alarm.clone())
    }

    fn approve_pr(&self, req: ApprovePrRequest) -> Result<Value, ProtocolError> {
        let mut guard = self.state.lock().unwrap();
        guard.approvals.push(req);
        Ok(json!({
            "recorded_approvals": guard.approvals.len()
        }))
    }

    fn destroy_fork(&self, req: DestroyForkRequest) -> Result<bool, ProtocolError> {
        let mut guard = self.state.lock().unwrap();
        let before = guard.extended.snapshot.active_forks.len();
        guard
            .extended
            .snapshot
            .active_forks
            .retain(|f| f.fork_id != req.fork_id);
        Ok(guard.extended.snapshot.active_forks.len() < before)
    }
}

async fn send_http_request(
    client: &Client<hyper_util::client::legacy::connect::HttpConnector, Full<Bytes>>,
    addr: SocketAddr,
    method: Method,
    path: &str,
    bearer: Option<&str>,
    origin: Option<&str>,
    body: Bytes,
) -> (StatusCode, HeaderMap, Bytes) {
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
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("read body")
        .to_bytes();
    (status, headers, bytes)
}

fn assert_security_headers(headers: &HeaderMap, route: &str) {
    let csp = headers
        .get(header::CONTENT_SECURITY_POLICY)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert_eq!(
        csp, CONTENT_SECURITY_POLICY,
        "strict CSP missing or drifted on `{route}`"
    );
    assert!(
        csp.contains("default-src 'self'"),
        "CSP must restrict default-src on `{route}`"
    );
    assert!(
        csp.contains("object-src 'none'"),
        "CSP must forbid object-src on `{route}`"
    );
    assert!(
        csp.contains("frame-ancestors 'none'"),
        "CSP must enforce clickjacking protection frame-ancestors 'none' on `{route}`"
    );
    assert_eq!(
        headers
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff"),
        "X-Content-Type-Options: nosniff missing on `{route}`"
    );
}

#[test]
fn prop_web_console_security_headers_and_bearer_auth_invariants() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let expected_token = "fw-prop-secret-token-2026";
    let base_extended = ConsoleExtendedSnapshot {
        snapshot: DashboardSnapshot {
            project_name: "sec-prop-console".to_string(),
            approval_mode: ApprovalMode::Ask,
            cloud: Some(CloudProvider::Aws),
            public_key_hex: "ab".repeat(32),
            active_forks: Vec::new(),
            recent_runs: Vec::new(),
            recent_receipts: Vec::new(),
            recent_incidents: Vec::new(),
            queued_jobs: Vec::new(),
        },
        active_alarms: Vec::new(),
        dashboards: Vec::new(),
        changelog: Vec::new(),
        push_subscriptions_count: 0,
        feature_profiles: Vec::new(),
        telemetry_summary: Default::default(),
        aws_emulator: None,
        aws_live: None,
        feature_aggregate: None,
        fork_topology: None,
        replay_sessions: Vec::new(),
        pr_approvals: Vec::new(),
    };

    let handler = Arc::new(LiveTestConsoleHandler::new(base_extended));
    let server = rt
        .block_on(start_interactive_ui_server_with_vapid(
            "127.0.0.1:0".parse().unwrap(),
            handler,
            Some(expected_token.to_string()),
            VapidKeyPair::generate(),
        ))
        .expect("start interactive UI server");
    let addr = server.local_addr();
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();

    let mut known_spa_paths: Vec<String> = vec![
        "/".to_string(),
        "/index.html".to_string(),
        "/manifest.webmanifest".to_string(),
        "/sw.js".to_string(),
        "/icon.svg".to_string(),
        "/healthz".to_string(),
        "/api/push/vapid-public-key".to_string(),
        "/api/snapshot".to_string(),
        "/api/extended-snapshot".to_string(),
    ];
    for asset in ConsoleDistAssets::iter() {
        known_spa_paths.push(format!("/{}", asset.as_ref()));
    }

    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig {
        cases: 96,
        failure_persistence: None,
        ..ProptestConfig::default()
    });
    let strategy = (
        prop::sample::select(known_spa_paths),
        "/[a-z0-9/_-]{1,24}",
        "[a-zA-Z0-9_-]{1,24}"
            .prop_filter("must differ from real token", move |t| t != expected_token),
        prop::sample::select(vec![
            "/api/actions/ack-alarm",
            "/api/actions/approve-pr",
            "/api/actions/destroy-fork",
            "/api/push/subscribe",
        ]),
        "[a-z]{3,10}\\.evil\\.example",
    );

    runner
        .run(
            &strategy,
            |(known_path, unknown_path, bad_token, mutation_path, evil_host)| {
                rt.block_on(async {
                    // 1. Known SPA/static/API GET path always carries strict CSP + nosniff.
                    let (st_known, hdr_known, _) = send_http_request(
                        &client,
                        addr,
                        Method::GET,
                        &known_path,
                        Some(expected_token),
                        None,
                        Bytes::new(),
                    )
                    .await;
                    assert_eq!(st_known, StatusCode::OK, "path `{known_path}` failed");
                    assert_security_headers(&hdr_known, &known_path);

                    // 2. Arbitrary unknown path (404) still carries strict CSP + nosniff.
                    let unmapped = format!("/unmapped{unknown_path}");
                    let (st_404, hdr_404, _) = send_http_request(
                        &client,
                        addr,
                        Method::GET,
                        &unmapped,
                        Some(expected_token),
                        None,
                        Bytes::new(),
                    )
                    .await;
                    assert_eq!(st_404, StatusCode::NOT_FOUND);
                    assert_security_headers(&hdr_404, &unmapped);

                    // 3. Mutation endpoint without Bearer token -> 401 + security headers.
                    let (st_noauth, hdr_noauth, _) = send_http_request(
                        &client,
                        addr,
                        Method::POST,
                        mutation_path,
                        None,
                        Some(&format!("http://{addr}")),
                        Bytes::from_static(b"{}"),
                    )
                    .await;
                    assert_eq!(st_noauth, StatusCode::UNAUTHORIZED);
                    assert_security_headers(&hdr_noauth, mutation_path);

                    // 4. Mutation endpoint with arbitrary wrong Bearer token -> 401 + security headers.
                    let (st_badauth, hdr_badauth, _) = send_http_request(
                        &client,
                        addr,
                        Method::POST,
                        mutation_path,
                        Some(&bad_token),
                        Some(&format!("http://{addr}")),
                        Bytes::from_static(b"{}"),
                    )
                    .await;
                    assert_eq!(st_badauth, StatusCode::UNAUTHORIZED);
                    assert_security_headers(&hdr_badauth, mutation_path);

                    // 5. Mutation endpoint with arbitrary cross-origin Origin header -> 403 CSRF + security headers.
                    let evil_origin = format!("https://{evil_host}");
                    let (st_csrf, hdr_csrf, _) = send_http_request(
                        &client,
                        addr,
                        Method::POST,
                        mutation_path,
                        Some(expected_token),
                        Some(&evil_origin),
                        Bytes::from_static(b"{}"),
                    )
                    .await;
                    assert_eq!(st_csrf, StatusCode::FORBIDDEN);
                    assert_security_headers(&hdr_csrf, mutation_path);
                });
                Ok(())
            },
        )
        .expect("security header & bearer auth property test must pass");

    rt.block_on(server.shutdown());
}

// ---------------------------------------------------------------------------
// 4. Differential Test: Live Interactive UI Server vs Direct Handler Output
// ---------------------------------------------------------------------------

#[tokio::test]
async fn differential_live_ui_server_snapshots_match_direct_handler_exactly() {
    let signer = ReceiptSigner::from_seed_bytes([0xCDu8; 32]);
    let cfg = ForgewayConfig {
        project: ProjectConfig {
            name: "diff-console-fleet".to_string(),
            default_branch: "main".to_string(),
            cloud: Some(CloudProvider::Gcp),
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
    let obs = generate_service_observability(
        &cfg,
        &["checkout-api".to_string(), "ledger-worker".to_string()],
        0.995,
        180.0,
    );
    let changelog_entry = sign_changelog_entry(
        &signer,
        ChangeLogRecordInput {
            repo: "acme/diff-console-fleet".to_string(),
            pr_number: Some(901),
            commit_sha: "cafebabe901".to_string(),
            what_changed: "Optimize connection pool".to_string(),
            why_changed: "Eliminate p99 tail spikes".to_string(),
            checks_ran: vec!["tri-fork".to_string(), "browser-pixel-proof".to_string()],
            ai_council_passed: true,
            approved_by: "principal-eng".to_string(),
            approval_source: "console".to_string(),
            gate_action: GateAction::AutoMergeAllowed,
            receipt_id: Some("rcpt-diff-901".to_string()),
        },
    )
    .expect("sign changelog");

    let decision = GateDecision {
        effective_mode: ApprovalMode::Ask,
        computed_risk: RiskLevel::Medium,
        checks_passed: true,
        distinct_approver_satisfied: true,
        action: GateAction::AutoMergeAllowed,
        reasons: vec!["all deterministic proofs passed".to_string()],
    };

    let initial_extended = ConsoleExtendedSnapshot {
        snapshot: DashboardSnapshot {
            project_name: "diff-console-fleet".to_string(),
            approval_mode: ApprovalMode::Ask,
            cloud: Some(CloudProvider::Gcp),
            public_key_hex: signer.public_key_hex(),
            active_forks: vec![
                ForkHandle {
                    fork_id: "fork-diff-1".to_string(),
                    created_at_utc: "2026-12-01T10:00:00Z".to_string(),
                    source_dir: "/golden".to_string(),
                    fork_dir: "/forks/fork-diff-1".to_string(),
                    backend_used: StorageBackendKind::ApfsClone,
                    duration_ms: 9,
                    physical_delta_bytes: 8192,
                    logical_bytes: 2_097_152,
                    db_port: Some(15432),
                    virtual_time_offset_sec: 0,
                    network_sealed: true,
                    egress_stub_endpoint: Some("http://127.0.0.1:19001".to_string()),
                    masking: Some(MaskingReport {
                        files_scanned: 14,
                        fields_masked: 6,
                        secrets_scrubbed: 3,
                        seeded_accounts: vec!["test@acme.io".to_string()],
                    }),
                },
                ForkHandle {
                    fork_id: "fork-diff-2".to_string(),
                    created_at_utc: "2026-12-01T10:02:00Z".to_string(),
                    source_dir: "/golden".to_string(),
                    fork_dir: "/forks/fork-diff-2".to_string(),
                    backend_used: StorageBackendKind::Zfs,
                    duration_ms: 15,
                    physical_delta_bytes: 16384,
                    logical_bytes: 4_194_304,
                    db_port: None,
                    virtual_time_offset_sec: -60,
                    network_sealed: true,
                    egress_stub_endpoint: None,
                    masking: None,
                },
            ],
            recent_runs: vec![ProofRunSummary {
                run_id: "run-diff-901".to_string(),
                created_at_utc: "2026-12-01T10:03:00Z".to_string(),
                repo: "acme/diff-console-fleet".to_string(),
                pr_number: Some(901),
                candidate_commit: "cafebabe901".to_string(),
                decision: decision.clone(),
                receipt_id: Some("rcpt-diff-901".to_string()),
                tri_fork_p99_delta_ms: None,
                browser_diff_pixels: None,
            }],
            recent_receipts: vec![SignedAuditReceipt {
                receipt_id: "rcpt-diff-901".to_string(),
                created_at_utc: "2026-12-01T10:03:01Z".to_string(),
                statement_sha256: "ef".repeat(32),
                compliance_controls: vec!["SOC2-CC6.1".to_string(), "SOC2-CC8.1".to_string()],
                decision,
                envelope: DsseEnvelope {
                    payload_type: "application/vnd.in-toto+json".to_string(),
                    payload_base64: "eyJzdGF0ZW1lbnQiOiJvayJ9".to_string(),
                    signatures: vec![DsseSignature {
                        keyid: signer.key_id(),
                        sig_base64: "c2ln".to_string(),
                    }],
                },
            }],
            recent_incidents: vec![IncidentReport {
                incident_id: "inc-diff-1".to_string(),
                alert: IncidentAlert {
                    incident_id: "inc-diff-1".to_string(),
                    source: AlertSource::Datadog,
                    service: "checkout-api".to_string(),
                    title: "Checkout 502 surge".to_string(),
                    triggered_at_utc: "2026-12-01T09:55:00Z".to_string(),
                    failing_route: Some("POST /v1/checkout".to_string()),
                    error_rate_pct: Some(7.5),
                    metadata: BTreeMap::from([("region".to_string(), "us-central1".to_string())]),
                },
                selected_snapshot_id: Some("snap-pre-inc-1".to_string()),
                repro_fork_id: Some("fork-diff-1".to_string()),
                status: IncidentReproStatus::FixProven,
                failing_exchange_ids: vec!["ex-99".to_string()],
                before_5xx_count: 18,
                after_5xx_count: Some(0),
                proven_fix_commit: Some("cafebabe901".to_string()),
                receipt_id: Some("rcpt-diff-901".to_string()),
                pr_title: Some("Fix checkout 502".to_string()),
                pr_body_markdown: Some("## Proven Fix".to_string()),
            }],
            queued_jobs: vec![ControlJob {
                job_id: "job-diff-1".to_string(),
                kind: JobKind::PrProof,
                status: JobStatus::Pending,
                repo: "acme/diff-console-fleet".to_string(),
                pr_number: Some(902),
                commit_sha: "feedface902".to_string(),
                payload_json: r#"{"environment":"staging"}"#.to_string(),
                worker_id: None,
                created_at_utc: "2026-12-01T10:04:00Z".to_string(),
                updated_at_utc: "2026-12-01T10:04:00Z".to_string(),
                attempts: 0,
                last_error: None,
            }],
        },
        active_alarms: vec![
            ActiveAlarm {
                alarm_id: "alm-diff-firing".to_string(),
                rule_id: "checkout-api-slo".to_string(),
                service: "checkout-api".to_string(),
                severity: RiskLevel::Critical,
                state: AlarmState::Firing,
                title: "Checkout SLO burn rate".to_string(),
                summary: "5xx rate 6.2%".to_string(),
                error_rate: 0.062,
                p99_ms: 480.5,
                failing_route: Some("POST /v1/checkout".to_string()),
                triggered_at_utc: "2026-12-01T10:05:00Z".to_string(),
                acknowledged_by: None,
                acknowledged_at_utc: None,
                escalation_level: 2,
                assigned_oncall: Some("sre-lead".to_string()),
            },
            ActiveAlarm {
                alarm_id: "alm-diff-ack".to_string(),
                rule_id: "ledger-worker-slo".to_string(),
                service: "ledger-worker".to_string(),
                severity: RiskLevel::High,
                state: AlarmState::Acknowledged,
                title: "Ledger queue latency".to_string(),
                summary: "p99=320ms".to_string(),
                error_rate: 0.005,
                p99_ms: 320.0,
                failing_route: None,
                triggered_at_utc: "2026-12-01T09:50:00Z".to_string(),
                acknowledged_by: Some("sre-primary".to_string()),
                acknowledged_at_utc: Some("2026-12-01T09:55:00Z".to_string()),
                escalation_level: 1,
                assigned_oncall: Some("sre-primary".to_string()),
            },
        ],
        dashboards: obs.dashboards,
        changelog: vec![changelog_entry],
        push_subscriptions_count: 0,
        feature_profiles: Vec::new(),
        telemetry_summary: Default::default(),
        aws_emulator: None,
        aws_live: None,
        feature_aggregate: None,
        fork_topology: None,
        replay_sessions: Vec::new(),
        pr_approvals: Vec::new(),
    };

    let token = "diff-console-token";
    let handler = Arc::new(LiveTestConsoleHandler::new(initial_extended));
    let server = start_interactive_ui_server_with_vapid(
        "127.0.0.1:0".parse().unwrap(),
        Arc::clone(&handler) as Arc<dyn InteractiveConsoleHandler>,
        Some(token.to_string()),
        VapidKeyPair::generate(),
    )
    .await
    .expect("start UI server");
    let addr = server.local_addr();
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();

    // Helper: assert HTTP `/api/snapshot` and `/api/extended-snapshot` match direct handler output 100%.
    let assert_http_matches_handler = |expected_push_subs: usize| {
        let client = client.clone();
        let handler = Arc::clone(&handler);
        async move {
            let mut direct_ext = handler
                .extended_snapshot()
                .expect("direct extended_snapshot");
            direct_ext.push_subscriptions_count =
                direct_ext.push_subscriptions_count.max(expected_push_subs);
            let direct_snap_val =
                serde_json::to_value(&direct_ext.snapshot).expect("direct snapshot value");
            let direct_ext_val =
                serde_json::to_value(&direct_ext).expect("direct extended snapshot value");

            let (st_snap, hdr_snap, body_snap) = send_http_request(
                &client,
                addr,
                Method::GET,
                "/api/snapshot",
                Some(token),
                None,
                Bytes::new(),
            )
            .await;
            assert_eq!(st_snap, StatusCode::OK);
            assert_security_headers(&hdr_snap, "/api/snapshot");
            let http_snap_val: Value =
                serde_json::from_slice(&body_snap).expect("parse /api/snapshot JSON");
            assert_eq!(
                http_snap_val, direct_snap_val,
                "HTTP /api/snapshot must match direct handler.extended_snapshot().snapshot field-for-field"
            );

            let (st_ext, hdr_ext, body_ext) = send_http_request(
                &client,
                addr,
                Method::GET,
                "/api/extended-snapshot",
                Some(token),
                None,
                Bytes::new(),
            )
            .await;
            assert_eq!(st_ext, StatusCode::OK);
            assert_security_headers(&hdr_ext, "/api/extended-snapshot");
            let http_ext_val: Value =
                serde_json::from_slice(&body_ext).expect("parse /api/extended-snapshot JSON");
            assert_eq!(
                http_ext_val, direct_ext_val,
                "HTTP /api/extended-snapshot must match direct handler.extended_snapshot() field-for-field"
            );
        }
    };

    // Phase 1: Initial state differential check.
    assert_http_matches_handler(0).await;

    // Phase 2: Perform interactive mutations over HTTP and re-verify 100% differential parity.
    let loopback_origin = format!("http://{addr}");

    let (ack_st, _, ack_body) = send_http_request(
        &client,
        addr,
        Method::POST,
        "/api/actions/ack-alarm",
        Some(token),
        Some(&loopback_origin),
        Bytes::from(
            serde_json::to_vec(&AckAlarmRequest {
                alarm_id: "alm-diff-firing".to_string(),
                actor: "diff-operator".to_string(),
            })
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(ack_st, StatusCode::OK);
    let ack_json: Value = serde_json::from_slice(&ack_body).unwrap();
    assert_eq!(ack_json["acknowledged"], json!(true));
    assert_eq!(ack_json["alarm"]["state"], json!("acknowledged"));

    let (app_st, _, app_body) = send_http_request(
        &client,
        addr,
        Method::POST,
        "/api/actions/approve-pr",
        Some(token),
        Some(&loopback_origin),
        Bytes::from(
            serde_json::to_vec(&ApprovePrRequest {
                repo: "acme/diff-console-fleet".to_string(),
                pr_number: 902,
                commit_sha: "feedface902".to_string(),
                actor: "diff-approver".to_string(),
                approved: true,
            })
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(app_st, StatusCode::OK);
    let app_json: Value = serde_json::from_slice(&app_body).unwrap();
    assert_eq!(app_json["recorded"], json!(true));
    assert_eq!(app_json["detail"]["recorded_approvals"], json!(1));
    assert_eq!(handler.state.lock().unwrap().approvals.len(), 1);

    let (del_st, _, del_body) = send_http_request(
        &client,
        addr,
        Method::POST,
        "/api/actions/destroy-fork",
        Some(token),
        Some(&loopback_origin),
        Bytes::from(
            serde_json::to_vec(&DestroyForkRequest {
                fork_id: "fork-diff-2".to_string(),
            })
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(del_st, StatusCode::OK);
    let del_json: Value = serde_json::from_slice(&del_body).unwrap();
    assert_eq!(del_json["removed"], json!(true));

    let sub_keys = SubscriberPushKeys::generate();
    let (sub_st, _, sub_body) = send_http_request(
        &client,
        addr,
        Method::POST,
        "/api/push/subscribe",
        Some(token),
        Some(&loopback_origin),
        Bytes::from(
            serde_json::to_vec(&PushSubscriptionRequest {
                endpoint: "https://push.example.test/sub/diff-1".to_string(),
                p256dh: sub_keys.p256dh_base64url(),
                auth: sub_keys.auth_base64url(),
            })
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(sub_st, StatusCode::OK);
    let sub_json: Value = serde_json::from_slice(&sub_body).unwrap();
    assert_eq!(sub_json["push_subscriptions_count"], json!(1));

    // Re-check 100% differential JSON parity after all interactive mutations!
    assert_http_matches_handler(1).await;

    server.shutdown().await;
}
