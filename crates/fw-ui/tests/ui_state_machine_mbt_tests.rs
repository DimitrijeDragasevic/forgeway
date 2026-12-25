//! Stateful Model-Based Testing (MBT) suites for `fw-ui`:
//! 3. `TuiApp` Keyboard, Tab, Selection & Render State Machine (`TuiModelOracle`).
//! 4. `PushSubscriptionStore` Lifecycle, Persistence, Capacity & RFC 8291/VAPID MBT (`WebPushOracle`).

use std::collections::{BTreeMap, HashSet};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use chrono::Utc;
use crossterm::event::KeyCode;
use fw_protocol::{
    AlertSource, ApprovalMode, CloudProvider, ControlJob, DashboardSnapshot, DsseEnvelope,
    DsseSignature, ForkHandle, GateAction, GateDecision, IncidentAlert, IncidentReport,
    IncidentReproStatus, JobKind, JobStatus, ProofRunSummary, RiskLevel, SignedAuditReceipt,
    StorageBackendKind,
};
use fw_telemetry::{ActiveAlarm, AlarmState};
use fw_ui::{
    decrypt_web_push_rfc8291, draw_dashboard_with_alarms_and_status, encrypt_web_push_rfc8291,
    verify_vapid_authorization_header, PushSubscriptionRequest, PushSubscriptionStore,
    SubscriberPushKeys, TuiApp, TuiTab, WebPushClient, AES128GCM_HEADER_LEN, MAX_PUSH_STORE_ROWS,
};
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use proptest::prelude::*;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, KeyPair, KeyUsagePurpose,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

// ===========================================================================
// 3. TuiApp Keyboard, Tab, Selection & Render State Machine MBT
// ===========================================================================

#[derive(Debug, Clone)]
enum TuiAction {
    Key(KeyCode),
    Resize {
        width: u16,
        height: u16,
    },
    UpdateSnapshot {
        queued_jobs: usize,
        active_forks: usize,
        recent_runs: usize,
        recent_incidents: usize,
        recent_receipts: usize,
    },
    SetAlarmState {
        alarm_idx: usize,
        state: AlarmState,
    },
    SetStatusNotice(Option<String>),
}

/// Independent reference model for `TuiApp` state transitions and render invariants.
struct TuiModelOracle {
    tab_idx: usize,
    selected: usize,
    should_quit: bool,
    list_lens: [usize; 5],
    alarm_states: Vec<AlarmState>,
    width: u16,
    height: u16,
    status_notice: Option<String>,
}

impl TuiModelOracle {
    fn new(list_lens: [usize; 5], alarm_states: Vec<AlarmState>, width: u16, height: u16) -> Self {
        Self {
            tab_idx: 0,
            selected: 0,
            should_quit: false,
            list_lens,
            alarm_states,
            width,
            height,
            status_notice: None,
        }
    }

    fn tab(&self) -> TuiTab {
        TuiTab::ALL[self.tab_idx]
    }

    fn current_len(&self) -> usize {
        self.list_lens[self.tab_idx]
    }

    fn firing_alarm_count(&self) -> usize {
        self.alarm_states
            .iter()
            .filter(|s| **s == AlarmState::Firing)
            .count()
    }

    fn apply(&mut self, action: &TuiAction) {
        match action {
            TuiAction::Key(key) => {
                let len = self.current_len();
                match key {
                    KeyCode::Tab | KeyCode::Right => {
                        self.tab_idx = (self.tab_idx + 1) % 5;
                        self.selected = 0;
                    }
                    KeyCode::BackTab | KeyCode::Left => {
                        self.tab_idx = (self.tab_idx + 4) % 5;
                        self.selected = 0;
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if len == 0 {
                            self.selected = 0;
                        } else {
                            let base = self.selected.min(len - 1);
                            self.selected = (base + 1) % len;
                        }
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        if len == 0 {
                            self.selected = 0;
                        } else {
                            let base = self.selected.min(len - 1);
                            self.selected = if base == 0 { len - 1 } else { base - 1 };
                        }
                    }
                    KeyCode::Char('1') => {
                        self.tab_idx = 0;
                        self.selected = 0;
                    }
                    KeyCode::Char('2') => {
                        self.tab_idx = 1;
                        self.selected = 0;
                    }
                    KeyCode::Char('3') => {
                        self.tab_idx = 2;
                        self.selected = 0;
                    }
                    KeyCode::Char('4') => {
                        self.tab_idx = 3;
                        self.selected = 0;
                    }
                    KeyCode::Char('5') => {
                        self.tab_idx = 4;
                        self.selected = 0;
                    }
                    KeyCode::Char('r' | 'R') => {
                        if len == 0 {
                            self.selected = 0;
                        } else if self.selected >= len {
                            self.selected = len - 1;
                        }
                    }
                    KeyCode::Char('q' | 'Q') | KeyCode::Esc => {
                        self.should_quit = true;
                    }
                    _ => {}
                }
            }
            TuiAction::Resize { width, height } => {
                self.width = *width;
                self.height = *height;
            }
            TuiAction::UpdateSnapshot {
                queued_jobs,
                active_forks,
                recent_runs,
                recent_incidents,
                recent_receipts,
            } => {
                self.list_lens = [
                    *queued_jobs,
                    *active_forks,
                    *recent_runs,
                    *recent_incidents,
                    *recent_receipts,
                ];
            }
            TuiAction::SetAlarmState { alarm_idx, state } => {
                if !self.alarm_states.is_empty() {
                    let idx = alarm_idx % self.alarm_states.len();
                    self.alarm_states[idx] = *state;
                }
            }
            TuiAction::SetStatusNotice(notice) => {
                self.status_notice = notice.clone();
            }
        }
    }
}

fn build_snapshot_with_lens(lens: [usize; 5]) -> DashboardSnapshot {
    let decision = GateDecision {
        effective_mode: ApprovalMode::Ask,
        computed_risk: RiskLevel::Medium,
        checks_passed: true,
        distinct_approver_satisfied: true,
        action: GateAction::AutoMergeAllowed,
        reasons: vec!["ok".to_string()],
    };

    let queued_jobs = (0..lens[0])
        .map(|i| ControlJob {
            job_id: format!("job-{i}"),
            kind: JobKind::PrProof,
            status: JobStatus::Running,
            repo: "acme/core".to_string(),
            pr_number: Some((i + 1) as u64),
            commit_sha: format!("deadbeef{i:04x}"),
            payload_json: "{}".to_string(),
            worker_id: Some("wk-1".to_string()),
            created_at_utc: "2026-12-01T00:00:00Z".to_string(),
            updated_at_utc: "2026-12-01T00:01:00Z".to_string(),
            attempts: 1,
            last_error: None,
        })
        .collect();

    let active_forks = (0..lens[1])
        .map(|i| ForkHandle {
            fork_id: format!("fork-{i}"),
            fork_dir: format!("/forks/fork-{i}"),
            created_at_utc: "2026-12-01T00:00:00Z".to_string(),
            source_dir: "/golden".to_string(),
            backend_used: StorageBackendKind::ApfsClone,
            duration_ms: 12 + i as u64,
            physical_delta_bytes: 4096,
            logical_bytes: 1_048_576,
            db_port: Some(5432 + i as u16),
            virtual_time_offset_sec: 0,
            network_sealed: true,
            egress_stub_endpoint: None,
            masking: None,
        })
        .collect();

    let recent_runs = (0..lens[2])
        .map(|i| ProofRunSummary {
            run_id: format!("run-{i}"),
            created_at_utc: "2026-12-01T00:00:00Z".to_string(),
            repo: "acme/core".to_string(),
            pr_number: Some((i + 10) as u64),
            candidate_commit: format!("cafebabe{i:04x}"),
            decision: decision.clone(),
            receipt_id: Some(format!("rcpt-{i}")),
            tri_fork_p99_delta_ms: None,
            browser_diff_pixels: None,
        })
        .collect();

    let recent_incidents = (0..lens[3])
        .map(|i| IncidentReport {
            incident_id: format!("inc-{i}"),
            alert: IncidentAlert {
                incident_id: format!("inc-{i}"),
                source: AlertSource::Datadog,
                service: format!("svc-{i}"),
                title: "5xx spike".to_string(),
                triggered_at_utc: "2026-12-01T00:00:00Z".to_string(),
                failing_route: Some("POST /pay".to_string()),
                error_rate_pct: Some(2.5),
                metadata: BTreeMap::new(),
            },
            selected_snapshot_id: Some("snap-1".to_string()),
            repro_fork_id: Some(format!("fork-{i}")),
            status: IncidentReproStatus::FixProven,
            failing_exchange_ids: vec!["ex-1".to_string()],
            before_5xx_count: 10,
            after_5xx_count: Some(0),
            proven_fix_commit: Some("abc12345".to_string()),
            receipt_id: None,
            pr_title: None,
            pr_body_markdown: None,
        })
        .collect();

    let recent_receipts = (0..lens[4])
        .map(|i| SignedAuditReceipt {
            receipt_id: format!("rcpt-{i}"),
            created_at_utc: "2026-12-01T00:00:00Z".to_string(),
            statement_sha256: "ab".repeat(32),
            compliance_controls: vec!["SOC2-CC7.2".to_string()],
            decision: decision.clone(),
            envelope: DsseEnvelope {
                payload_type: "application/vnd.in-toto+json".to_string(),
                payload_base64: "e30=".to_string(),
                signatures: vec![DsseSignature {
                    keyid: "fw-ed25519-test".to_string(),
                    sig_base64: "AAAA".to_string(),
                }],
            },
        })
        .collect();

    DashboardSnapshot {
        project_name: "mbt-tui-fleet".to_string(),
        approval_mode: ApprovalMode::Ask,
        cloud: Some(CloudProvider::Aws),
        public_key_hex: "cd".repeat(32),
        active_forks,
        recent_runs,
        recent_receipts,
        recent_incidents,
        queued_jobs,
    }
}

fn build_alarms_from_states(states: &[AlarmState]) -> Vec<ActiveAlarm> {
    states
        .iter()
        .enumerate()
        .map(|(i, state)| ActiveAlarm {
            alarm_id: format!("alm-{i}"),
            rule_id: format!("rule-{i}"),
            service: format!("api-{i}"),
            severity: RiskLevel::High,
            state: *state,
            title: format!("p99 breach {i}"),
            summary: "SLO violated".to_string(),
            error_rate: 0.042,
            p99_ms: 412.5,
            failing_route: Some("GET /v1/orders".to_string()),
            triggered_at_utc: "2026-12-01T00:00:00Z".to_string(),
            acknowledged_by: (*state == AlarmState::Acknowledged).then(|| "oncall-sre".to_string()),
            acknowledged_at_utc: (*state == AlarmState::Acknowledged)
                .then(|| "2026-12-01T00:05:00Z".to_string()),
            escalation_level: 1,
            assigned_oncall: Some("sre-primary".to_string()),
        })
        .collect()
}

fn render_tui_to_string(
    app: &TuiApp,
    snapshot: &DashboardSnapshot,
    alarms: &[ActiveAlarm],
    status_notice: Option<&str>,
    width: u16,
    height: u16,
) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("create TestBackend terminal");
    terminal
        .draw(|frame| {
            draw_dashboard_with_alarms_and_status(frame, snapshot, alarms, app, status_notice)
        })
        .expect("draw_dashboard_with_alarms_and_status must never fail");

    let buffer = terminal.backend().buffer();
    let mut lines = Vec::with_capacity(usize::from(height));
    for y in 0..height {
        let mut line = String::with_capacity(usize::from(width));
        for x in 0..width {
            if let Some(cell) = buffer.cell((x, y)) {
                line.push_str(cell.symbol());
            }
        }
        lines.push(line.trim_end().to_string());
    }
    lines.join("\n")
}

fn arb_tui_key() -> impl Strategy<Value = KeyCode> {
    prop_oneof![
        Just(KeyCode::Tab),
        Just(KeyCode::Right),
        Just(KeyCode::BackTab),
        Just(KeyCode::Left),
        Just(KeyCode::Down),
        Just(KeyCode::Char('j')),
        Just(KeyCode::Up),
        Just(KeyCode::Char('k')),
        Just(KeyCode::Char('1')),
        Just(KeyCode::Char('2')),
        Just(KeyCode::Char('3')),
        Just(KeyCode::Char('4')),
        Just(KeyCode::Char('5')),
        Just(KeyCode::Char('r')),
        Just(KeyCode::Char('R')),
        Just(KeyCode::Char('q')),
        Just(KeyCode::Char('Q')),
        Just(KeyCode::Esc),
        Just(KeyCode::Char('x')),
        Just(KeyCode::Enter),
    ]
}

fn arb_alarm_state() -> impl Strategy<Value = AlarmState> {
    prop_oneof![
        Just(AlarmState::Firing),
        Just(AlarmState::Acknowledged),
        Just(AlarmState::Resolved),
    ]
}

fn arb_tui_action() -> impl Strategy<Value = TuiAction> {
    prop_oneof![
        5 => arb_tui_key().prop_map(TuiAction::Key),
        2 => (24u16..=160u16, 12u16..=45u16)
            .prop_map(|(width, height)| TuiAction::Resize { width, height }),
        2 => (0usize..=6, 0usize..=6, 0usize..=6, 0usize..=6, 0usize..=6).prop_map(
            |(queued_jobs, active_forks, recent_runs, recent_incidents, recent_receipts)| {
                TuiAction::UpdateSnapshot {
                    queued_jobs,
                    active_forks,
                    recent_runs,
                    recent_incidents,
                    recent_receipts,
                }
            }
        ),
        2 => (0usize..3, arb_alarm_state())
            .prop_map(|(alarm_idx, state)| TuiAction::SetAlarmState { alarm_idx, state }),
        1 => prop_oneof![
            Just(None),
            Just(Some("Refresh failed: timeout".to_string())),
            Just(Some("Synced".to_string())),
        ]
        .prop_map(TuiAction::SetStatusNotice),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 28,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn mbt_tui_app_keyboard_tab_selection_and_render_matches_oracle(
        init_lens in prop::array::uniform5(0usize..=5usize),
        init_alarms in proptest::collection::vec(arb_alarm_state(), 1..=3),
        init_w in 40u16..=140u16,
        init_h in 14u16..=40u16,
        actions in proptest::collection::vec(arb_tui_action(), 12..=36),
    ) {
        let mut app = TuiApp::new();
        let mut oracle = TuiModelOracle::new(init_lens, init_alarms, init_w, init_h);
        let mut snapshot = build_snapshot_with_lens(oracle.list_lens);
        let mut alarms = build_alarms_from_states(&oracle.alarm_states);

        for action in &actions {
            match action {
                TuiAction::Key(key) => {
                    let len = app.current_list_len(&snapshot);
                    app.handle_key_code(*key, len);
                }
                TuiAction::UpdateSnapshot {
                    queued_jobs,
                    active_forks,
                    recent_runs,
                    recent_incidents,
                    recent_receipts,
                } => {
                    snapshot = build_snapshot_with_lens([
                        *queued_jobs,
                        *active_forks,
                        *recent_runs,
                        *recent_incidents,
                        *recent_receipts,
                    ]);
                }
                TuiAction::SetAlarmState { .. } => {}
                TuiAction::Resize { .. } | TuiAction::SetStatusNotice(_) => {}
            }

            oracle.apply(action);
            if matches!(action, TuiAction::SetAlarmState { .. }) {
                alarms = build_alarms_from_states(&oracle.alarm_states);
            }

            // State parity assertions against independent oracle.
            prop_assert_eq!(app.tab, oracle.tab());
            prop_assert_eq!(app.selected, oracle.selected);
            prop_assert_eq!(app.should_quit, oracle.should_quit);
            prop_assert_eq!(app.current_list_len(&snapshot), oracle.current_len());

            // Selection bounds invariant after any navigation or refresh key.
            if matches!(
                action,
                TuiAction::Key(
                    KeyCode::Down
                        | KeyCode::Up
                        | KeyCode::Char('j' | 'k' | 'r' | 'R' | '1'..='5')
                        | KeyCode::Tab
                        | KeyCode::BackTab
                        | KeyCode::Left
                        | KeyCode::Right
                )
            ) {
                let len = oracle.current_len();
                if len == 0 {
                    prop_assert_eq!(app.selected, 0);
                } else {
                    prop_assert!(app.selected < len);
                }
            }

            // Render onto headless ratatui::TestBackend — must NEVER panic even if
            // snapshot just shrank below `app.selected` prior to a refresh key!
            let frame_str = render_tui_to_string(
                &app,
                &snapshot,
                &alarms,
                oracle.status_notice.as_deref(),
                oracle.width,
                oracle.height,
            );
            prop_assert_eq!(frame_str.split('\n').count(), usize::from(oracle.height));
            prop_assert!(frame_str.contains("FORGEWAY"));

            if oracle.firing_alarm_count() > 0 && oracle.width >= 36 {
                prop_assert!(
                    frame_str.contains("ALARM FIRING"),
                    "expected ALARM FIRING banner when {} alarms firing at {}x{}",
                    oracle.firing_alarm_count(),
                    oracle.width,
                    oracle.height
                );
            } else if oracle.firing_alarm_count() == 0 {
                prop_assert!(
                    !frame_str.contains("ALARM FIRING"),
                    "unexpected ALARM FIRING banner when zero alarms are firing"
                );
            }
        }
    }
}

// ===========================================================================
// 4. WebPushStore Subscription Lifecycle & RFC 8291/VAPID Encryption MBT
// ===========================================================================

const ENDPOINT_SLOTS: usize = 8;
const KEY_POOL_SIZE: usize = 8;

#[derive(Debug, Clone)]
enum InvalidSubKind {
    EmptyEndpoint,
    InsecureHttp,
    MetadataIp,
    BadP256dh,
    ShortAuth,
}

#[derive(Debug, Clone)]
enum WebPushAction {
    Subscribe {
        endpoint_slot: usize,
        key_slot: usize,
        local_marker: bool,
    },
    DuplicateSubscribe {
        endpoint_slot: usize,
        new_key_slot: usize,
    },
    SubscribeInvalid(InvalidSubKind),
    Unsubscribe {
        endpoint_slot: usize,
    },
    PruneGone410 {
        endpoint_slot: usize,
    },
    EncryptPayload {
        endpoint_slot: usize,
        payload: Vec<u8>,
        tamper_byte_idx: usize,
    },
    VerifyVapidToken {
        endpoint_slot: usize,
    },
    ReloadStore,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OracleSubEntry {
    endpoint: String,
    key_slot: usize,
    p256dh: String,
    auth: String,
}

struct WebPushOracle {
    subs: BTreeMap<String, OracleSubEntry>,
    vapid_pub_b64: String,
}

impl WebPushOracle {
    fn new(vapid_pub_b64: String) -> Self {
        Self {
            subs: BTreeMap::new(),
            vapid_pub_b64,
        }
    }

    fn endpoint_for(slot: usize, local_marker: bool) -> String {
        let idx = slot % ENDPOINT_SLOTS;
        if local_marker {
            format!("local-push://device-{idx}")
        } else {
            format!("https://push.forgeway.test/sub/{idx}")
        }
    }
}

fn arb_web_push_action() -> impl Strategy<Value = WebPushAction> {
    prop_oneof![
        3 => (0usize..ENDPOINT_SLOTS, 0usize..KEY_POOL_SIZE, any::<bool>()).prop_map(
            |(endpoint_slot, key_slot, local_marker)| WebPushAction::Subscribe {
                endpoint_slot,
                key_slot,
                local_marker,
            }
        ),
        2 => (0usize..ENDPOINT_SLOTS, 0usize..KEY_POOL_SIZE).prop_map(
            |(endpoint_slot, new_key_slot)| WebPushAction::DuplicateSubscribe {
                endpoint_slot,
                new_key_slot,
            }
        ),
        1 => prop_oneof![
            Just(InvalidSubKind::EmptyEndpoint),
            Just(InvalidSubKind::InsecureHttp),
            Just(InvalidSubKind::MetadataIp),
            Just(InvalidSubKind::BadP256dh),
            Just(InvalidSubKind::ShortAuth),
        ]
        .prop_map(WebPushAction::SubscribeInvalid),
        2 => (0usize..ENDPOINT_SLOTS).prop_map(|endpoint_slot| WebPushAction::Unsubscribe {
            endpoint_slot,
        }),
        2 => (0usize..ENDPOINT_SLOTS).prop_map(|endpoint_slot| WebPushAction::PruneGone410 {
            endpoint_slot,
        }),
        3 => (
            0usize..ENDPOINT_SLOTS,
            proptest::collection::vec(any::<u8>(), 0..=256),
            0usize..512usize,
        )
            .prop_map(|(endpoint_slot, payload, tamper_byte_idx)| {
                WebPushAction::EncryptPayload {
                    endpoint_slot,
                    payload,
                    tamper_byte_idx,
                }
            }),
        1 => (0usize..ENDPOINT_SLOTS).prop_map(|endpoint_slot| WebPushAction::VerifyVapidToken {
            endpoint_slot,
        }),
        2 => Just(WebPushAction::ReloadStore),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 24,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn mbt_web_push_store_lifecycle_persistence_and_rfc8291_crypto_matches_oracle(
        actions in proptest::collection::vec(arb_web_push_action(), 10..=28),
    ) {
        let temp_dir = TempDir::new().expect("create tempdir");
        let db_path = temp_dir.path().join("push_mbt.sqlite");

        // Pre-generate real P-256 subscriber identities for this sequence.
        let key_pool: Vec<SubscriberPushKeys> =
            (0..KEY_POOL_SIZE).map(|_| SubscriberPushKeys::generate()).collect();

        let mut store = PushSubscriptionStore::open(&db_path).expect("open store");
        let mut vapid = store.load_or_create_vapid_keypair().expect("create vapid");
        let mut oracle = WebPushOracle::new(vapid.public_key_base64url());

        for action in &actions {
            match action {
                WebPushAction::Subscribe {
                    endpoint_slot,
                    key_slot,
                    local_marker,
                } => {
                    let ep = WebPushOracle::endpoint_for(*endpoint_slot, *local_marker);
                    let keys = &key_pool[*key_slot % KEY_POOL_SIZE];
                    let req = keys.to_subscription_request(ep.clone());
                    let count = store.upsert(&req).expect("valid subscribe must succeed");
                    oracle.subs.insert(
                        ep.clone(),
                        OracleSubEntry {
                            endpoint: ep,
                            key_slot: *key_slot % KEY_POOL_SIZE,
                            p256dh: req.p256dh,
                            auth: req.auth,
                        },
                    );
                    prop_assert_eq!(count, oracle.subs.len());
                }
                WebPushAction::DuplicateSubscribe {
                    endpoint_slot,
                    new_key_slot,
                } => {
                    // Pick an existing endpoint if one is active, otherwise use the slot's HTTPS endpoint.
                    let ep = oracle
                        .subs
                        .keys()
                        .nth(*endpoint_slot % oracle.subs.len().max(1))
                        .cloned()
                        .unwrap_or_else(|| WebPushOracle::endpoint_for(*endpoint_slot, false));
                    let keys = &key_pool[*new_key_slot % KEY_POOL_SIZE];
                    let req = keys.to_subscription_request(ep.clone());
                    let count = store.upsert(&req).expect("duplicate upsert must succeed");
                    oracle.subs.insert(
                        ep.clone(),
                        OracleSubEntry {
                            endpoint: ep,
                            key_slot: *new_key_slot % KEY_POOL_SIZE,
                            p256dh: req.p256dh,
                            auth: req.auth,
                        },
                    );
                    prop_assert_eq!(count, oracle.subs.len());
                }
                WebPushAction::SubscribeInvalid(kind) => {
                    let valid_keys = &key_pool[0];
                    let bad_req = match kind {
                        InvalidSubKind::EmptyEndpoint => PushSubscriptionRequest {
                            endpoint: "   ".to_string(),
                            p256dh: valid_keys.p256dh_base64url(),
                            auth: valid_keys.auth_base64url(),
                        },
                        InvalidSubKind::InsecureHttp => PushSubscriptionRequest {
                            endpoint: "http://push.forgeway.test/sub/bad".to_string(),
                            p256dh: valid_keys.p256dh_base64url(),
                            auth: valid_keys.auth_base64url(),
                        },
                        InvalidSubKind::MetadataIp => PushSubscriptionRequest {
                            endpoint: "https://169.254.169.254/latest/meta-data".to_string(),
                            p256dh: valid_keys.p256dh_base64url(),
                            auth: valid_keys.auth_base64url(),
                        },
                        InvalidSubKind::BadP256dh => PushSubscriptionRequest {
                            endpoint: "https://push.forgeway.test/sub/bad-key".to_string(),
                            p256dh: "AAAA".to_string(),
                            auth: valid_keys.auth_base64url(),
                        },
                        InvalidSubKind::ShortAuth => PushSubscriptionRequest {
                            endpoint: "https://push.forgeway.test/sub/short-auth".to_string(),
                            p256dh: valid_keys.p256dh_base64url(),
                            auth: "AAAA".to_string(),
                        },
                    };
                    prop_assert!(
                        store.upsert(&bad_req).is_err(),
                        "invalid subscription {kind:?} must be rejected"
                    );
                }
                WebPushAction::Unsubscribe { endpoint_slot }
                | WebPushAction::PruneGone410 { endpoint_slot } => {
                    let ep = if !oracle.subs.is_empty() && endpoint_slot % 2 == 0 {
                        oracle
                            .subs
                            .keys()
                            .nth(*endpoint_slot % oracle.subs.len())
                            .cloned()
                            .unwrap()
                    } else {
                        WebPushOracle::endpoint_for(*endpoint_slot, false)
                    };
                    let removed = store.remove(&ep).expect("remove");
                    let expected_removed = oracle.subs.remove(&ep).is_some();
                    prop_assert_eq!(removed, expected_removed);
                }
                WebPushAction::EncryptPayload {
                    endpoint_slot,
                    payload,
                    tamper_byte_idx,
                } => {
                    if let Some(entry) = oracle
                        .subs
                        .values()
                        .nth(*endpoint_slot % oracle.subs.len().max(1))
                    {
                        let encrypted = encrypt_web_push_rfc8291(
                            &entry.p256dh,
                            &entry.auth,
                            payload,
                        )
                        .expect("RFC 8291 encrypt");
                        prop_assert!(encrypted.len() >= AES128GCM_HEADER_LEN + 17);

                        // Correct subscriber decrypts to exact plaintext.
                        let subscriber = &key_pool[entry.key_slot];
                        let decrypted = decrypt_web_push_rfc8291(
                            &encrypted,
                            subscriber.secret_key(),
                            &entry.auth,
                        )
                        .expect("RFC 8291 decrypt");
                        prop_assert_eq!(&decrypted, payload);

                        // Different subscriber key MUST fail decryption.
                        let wrong_subscriber = &key_pool[(entry.key_slot + 1) % KEY_POOL_SIZE];
                        prop_assert!(wrong_subscriber.decrypt(&encrypted).is_err());

                        // Flipping any byte in the ciphertext/tag or header salt/keyid MUST fail decryption.
                        let mut tampered = encrypted.clone();
                        // Pick a byte in salt (0..16), keyid (21..86), or ciphertext+tag (86..len).
                        let idx = *tamper_byte_idx % tampered.len();
                        let safe_idx = if (16..20).contains(&idx) {
                            // `rs` header bytes are checked as >=18, so redirect to ciphertext/tag for guaranteed AEAD failure.
                            tampered.len() - 1
                        } else {
                            idx
                        };
                        tampered[safe_idx] ^= 0x5A;
                        prop_assert!(
                            subscriber.decrypt(&tampered).is_err(),
                            "tampering byte {safe_idx}/{} must fail RFC 8291 verification",
                            tampered.len()
                        );
                    }
                }
                WebPushAction::VerifyVapidToken { endpoint_slot } => {
                    let ep = WebPushOracle::endpoint_for(*endpoint_slot, false);
                    let now = Utc::now().timestamp().max(0) as u64;
                    let exp = now + 3600;
                    let auth_hdr = vapid
                        .authorization_header_at(&ep, "mailto:ops@forgeway.test", exp)
                        .expect("mint VAPID header");

                    let (claims, pub_bytes) = verify_vapid_authorization_header(
                        &auth_hdr,
                        "https://push.forgeway.test",
                        now,
                    )
                    .expect("verify VAPID header");
                    prop_assert_eq!(claims.aud, "https://push.forgeway.test");
                    prop_assert_eq!(claims.exp, exp);
                    prop_assert_eq!(pub_bytes, vapid.public_key_bytes());

                    // Wrong audience or expired timestamp must be rejected.
                    prop_assert!(verify_vapid_authorization_header(
                        &auth_hdr,
                        "https://wrong.example",
                        now
                    )
                    .is_err());
                    prop_assert!(verify_vapid_authorization_header(
                        &auth_hdr,
                        "https://push.forgeway.test",
                        exp + 1
                    )
                    .is_err());
                }
                WebPushAction::ReloadStore => {
                    drop(store);
                    store = PushSubscriptionStore::open(&db_path).expect("reopen WAL store");
                    vapid = store
                        .load_or_create_vapid_keypair()
                        .expect("reload persisted VAPID keypair");
                    prop_assert_eq!(vapid.public_key_base64url(), oracle.vapid_pub_b64.clone());
                }
            }

            // Full state parity check after every single step.
            prop_assert_eq!(store.len().expect("len"), oracle.subs.len());
            prop_assert_eq!(store.is_empty().expect("is_empty"), oracle.subs.is_empty());

            let listed = store.list().expect("list");
            prop_assert_eq!(listed.len(), oracle.subs.len());
            let mut listed_map: BTreeMap<String, (String, String)> = BTreeMap::new();
            for item in listed {
                let prev = listed_map.insert(item.endpoint, (item.p256dh, item.auth));
                prop_assert!(prev.is_none(), "duplicate endpoint found in PushSubscriptionStore");
            }
            for (ep, exp) in &oracle.subs {
                prop_assert_eq!(
                    listed_map.get(ep),
                    Some(&(exp.p256dh.clone(), exp.auth.clone()))
                );
            }
        }
    }
}

#[test]
fn mbt_web_push_store_enforces_max_capacity_bound_on_overflow() {
    let temp_dir = TempDir::new().expect("tempdir");
    let db_path = temp_dir.path().join("cap.sqlite");
    let store = PushSubscriptionStore::open(&db_path).expect("open store");
    let keys = SubscriberPushKeys::generate();

    let total_inserts = MAX_PUSH_STORE_ROWS + 12;
    for i in 0..total_inserts {
        let req = keys.to_subscription_request(format!("https://push.forgeway.test/cap/{i:05}"));
        let count = store.upsert(&req).expect("upsert");
        assert!(
            count <= MAX_PUSH_STORE_ROWS,
            "store count {count} exceeded MAX_PUSH_STORE_ROWS ({MAX_PUSH_STORE_ROWS})"
        );
    }

    assert_eq!(store.len().expect("len"), MAX_PUSH_STORE_ROWS);
    drop(store);

    let reloaded = PushSubscriptionStore::open(&db_path).expect("reload");
    assert_eq!(reloaded.len().expect("reloaded len"), MAX_PUSH_STORE_ROWS);
}

// ---------------------------------------------------------------------------
// Live TLS 1.3 WebPushClient::broadcast + 410 Gone Auto-Pruning MBT
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ReceivedPush {
    path: String,
    auth_header: String,
    body: Vec<u8>,
}

struct MockTlsPushServer {
    addr: SocketAddr,
    ca_pem: Vec<u8>,
    gone_paths: Arc<Mutex<HashSet<String>>>,
    received: Arc<Mutex<Vec<ReceivedPush>>>,
}

async fn start_mock_tls_push_server() -> MockTlsPushServer {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "Forgeway MBT Push Root CA");
    ca_params.distinguished_name = dn;
    let ca_key = KeyPair::generate().expect("ca key");
    let ca_cert = ca_params.self_signed(&ca_key).expect("ca cert");
    let ca_pem = ca_cert.pem().into_bytes();

    let mut srv_params = CertificateParams::new(vec!["127.0.0.1".to_string()]).expect("srv params");
    srv_params.is_ca = IsCa::NoCa;
    let srv_key = KeyPair::generate().expect("srv key");
    let srv_cert = srv_params
        .signed_by(&srv_key, &ca_cert, &ca_key)
        .expect("sign srv cert");

    let cert_chain = vec![CertificateDer::from(srv_cert.der().to_vec())];
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(srv_key.serialize_der()));
    let tls_cfg = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(cert_chain, key_der)
        .expect("tls config");
    let acceptor = TlsAcceptor::from(Arc::new(tls_cfg));

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");

    let gone_paths: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
    let received: Arc<Mutex<Vec<ReceivedPush>>> = Arc::new(Mutex::new(Vec::new()));

    let gone_srv = Arc::clone(&gone_paths);
    let recv_srv = Arc::clone(&received);

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let gone = Arc::clone(&gone_srv);
            let recv = Arc::clone(&recv_srv);
            tokio::spawn(async move {
                let Ok(tls_stream) = acceptor.accept(stream).await else {
                    return;
                };
                let io = TokioIo::new(tls_stream);
                let svc = service_fn(move |req: Request<Incoming>| {
                    let gone = Arc::clone(&gone);
                    let recv = Arc::clone(&recv);
                    async move {
                        let path = req.uri().path().to_string();
                        let auth = req
                            .headers()
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or_default()
                            .to_string();
                        let body = req
                            .into_body()
                            .collect()
                            .await
                            .map(|c| c.to_bytes().to_vec())
                            .unwrap_or_default();

                        if gone.lock().unwrap().contains(&path) {
                            return Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::GONE)
                                    .body(Full::new(Bytes::from_static(b"expired")))
                                    .unwrap(),
                            );
                        }

                        recv.lock().unwrap().push(ReceivedPush {
                            path,
                            auth_header: auth,
                            body,
                        });
                        Ok::<_, Infallible>(
                            Response::builder()
                                .status(StatusCode::CREATED)
                                .body(Full::new(Bytes::new()))
                                .unwrap(),
                        )
                    }
                });
                let _ = http1::Builder::new().serve_connection(io, svc).await;
            });
        }
    });

    MockTlsPushServer {
        addr,
        ca_pem,
        gone_paths,
        received,
    }
}

#[derive(Debug, Clone)]
enum BroadcastMbtAction {
    Subscribe { slot: usize, key_slot: usize },
    MarkGone410 { slot: usize },
    Broadcast { payload: Vec<u8> },
    Reload,
}

fn arb_broadcast_actions() -> impl Strategy<Value = Vec<BroadcastMbtAction>> {
    proptest::collection::vec(
        prop_oneof![
            3 => (0usize..4, 0usize..4).prop_map(|(slot, key_slot)| BroadcastMbtAction::Subscribe { slot, key_slot }),
            2 => (0usize..4).prop_map(|slot| BroadcastMbtAction::MarkGone410 { slot }),
            2 => proptest::collection::vec(any::<u8>(), 4..=64)
                .prop_map(|payload| BroadcastMbtAction::Broadcast { payload }),
            1 => Just(BroadcastMbtAction::Reload),
        ],
        6..=14,
    )
}

#[test]
fn mbt_web_push_broadcast_and_410_pruning_matches_oracle() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let server = rt.block_on(start_mock_tls_push_server());
    let key_pool: Vec<SubscriberPushKeys> =
        (0..4).map(|_| SubscriberPushKeys::generate()).collect();

    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig {
        cases: 16,
        failure_persistence: None,
        ..ProptestConfig::default()
    });

    runner
        .run(&arb_broadcast_actions(), |actions| {
            server.gone_paths.lock().unwrap().clear();
            server.received.lock().unwrap().clear();

            rt.block_on(async {
                let temp_dir = TempDir::new().expect("tempdir");
                let db_path = temp_dir.path().join("broadcast_mbt.sqlite");
                let mut store = PushSubscriptionStore::open(&db_path).expect("open store");
                let vapid = store.load_or_create_vapid_keypair().expect("vapid");
                let client = WebPushClient::new(vapid.clone(), "mailto:mbt@forgeway.test")
                    .expect("client")
                    .with_root_certificate_pem(&server.ca_pem)
                    .expect("ca pem")
                    .with_allow_loopback_for_tests(true);

                // Oracle: endpoint -> key_slot
                let mut live_subs: BTreeMap<String, usize> = BTreeMap::new();
                let expected_aud = format!("https://{}", server.addr);

                for action in &actions {
                    match action {
                        BroadcastMbtAction::Subscribe { slot, key_slot } => {
                            let path = format!("/sub/{slot}");
                            let ep = format!("https://{}{path}", server.addr);
                            server.gone_paths.lock().unwrap().remove(&path);
                            let req = key_pool[*key_slot].to_subscription_request(ep.clone());
                            store.upsert(&req).expect("upsert");
                            live_subs.insert(ep, *key_slot);
                        }
                        BroadcastMbtAction::MarkGone410 { slot } => {
                            server
                                .gone_paths
                                .lock()
                                .unwrap()
                                .insert(format!("/sub/{slot}"));
                        }
                        BroadcastMbtAction::Broadcast { payload } => {
                            server.received.lock().unwrap().clear();
                            let report =
                                client.broadcast(&store, payload).await.expect("broadcast");

                            let gone_snapshot = server.gone_paths.lock().unwrap().clone();
                            let mut expected_pruned = Vec::new();
                            let mut expected_delivered = 0usize;
                            for ep in live_subs.keys() {
                                let path = ep.strip_prefix(&expected_aud).unwrap();
                                if gone_snapshot.contains(path) {
                                    expected_pruned.push(ep.clone());
                                } else {
                                    expected_delivered += 1;
                                }
                            }
                            for ep in &expected_pruned {
                                live_subs.remove(ep);
                            }

                            assert_eq!(report.delivered_count, expected_delivered);
                            assert_eq!(report.failed_endpoints.len(), 0);
                            let actual_pruned: HashSet<_> =
                                report.pruned_endpoints.into_iter().collect();
                            let exp_pruned_set: HashSet<_> = expected_pruned.into_iter().collect();
                            assert_eq!(actual_pruned, exp_pruned_set);

                            // Verify every delivered message had valid VAPID ES256 JWT + decrypts to exact payload.
                            let received = server.received.lock().unwrap().clone();
                            assert_eq!(received.len(), expected_delivered);
                            let now = Utc::now().timestamp().max(0) as u64;
                            for msg in received {
                                let (_, pub_bytes) = verify_vapid_authorization_header(
                                    &msg.auth_header,
                                    &expected_aud,
                                    now,
                                )
                                .expect("valid VAPID ES256 header");
                                assert_eq!(pub_bytes, vapid.public_key_bytes());

                                let ep = format!("{expected_aud}{}", msg.path);
                                let key_slot = *live_subs.get(&ep).expect("delivered sub is live");
                                let plain = key_pool[key_slot]
                                    .decrypt(&msg.body)
                                    .expect("decrypt RFC 8291 body");
                                assert_eq!(&plain, payload);
                            }
                        }
                        BroadcastMbtAction::Reload => {
                            drop(store);
                            store = PushSubscriptionStore::open(&db_path).expect("reopen");
                        }
                    }

                    assert_eq!(store.len().expect("len"), live_subs.len());
                }
            });

            Ok(())
        })
        .expect("live TLS WebPushClient broadcast + 410 pruning MBT must pass");
}
