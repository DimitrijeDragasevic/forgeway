//! Model-Based Testing (MBT) suites for `crates/mf-incident`:
//! 1. `IncidentStore` (SQLite WAL) & Golden Snapshot Selector State Machine
//! 2. Multi-Provider Webhook Normalization & `WebhookReplayGuard` State Machine
//! 3. Targeted regression tests for bugs discovered during MBT design

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use hmac::{Hmac, Mac};
use mf_incident::{
    parse_alert_webhook, select_pre_incident_snapshot, IncidentStore, WebhookReplayGuard,
};
use mf_protocol::{
    AlertSource, GoldenSnapshotEntry, IncidentAlert, IncidentReport, IncidentReproStatus,
};
use proptest::prelude::*;
use sha2::Sha256;
use tempfile::tempdir;

type HmacSha256 = Hmac<Sha256>;

const BASE_EPOCH_SECS: i64 = 1_765_000_000; // 2025-12-06T05:46:40Z
const SERVICES: &[&str] = &[
    "checkout-api",
    "payments-svc",
    "auth-gateway",
    "ledger-core",
];
const SNAPSHOT_SLOTS: usize = 10;
const INCIDENT_SLOTS: usize = 10;

fn ts_from_offset(offset_secs: i64) -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(BASE_EPOCH_SECS + offset_secs, 0).expect("valid utc timestamp")
}

fn format_rfc3339(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn parse_utc(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw.trim())
        .expect("valid rfc3339")
        .with_timezone(&Utc)
}

fn assert_snapshots_equal(actual: &GoldenSnapshotEntry, expected: &GoldenSnapshotEntry) {
    assert_eq!(actual.snapshot_id, expected.snapshot_id);
    assert_eq!(actual.created_at_utc, expected.created_at_utc);
    assert_eq!(actual.path, expected.path);
    assert_eq!(actual.commit_sha, expected.commit_sha);
}

fn assert_alerts_equal(actual: &IncidentAlert, expected: &IncidentAlert) {
    assert_eq!(actual.incident_id, expected.incident_id);
    assert_eq!(actual.source, expected.source);
    assert_eq!(actual.service, expected.service);
    assert_eq!(actual.title, expected.title);
    assert_eq!(actual.triggered_at_utc, expected.triggered_at_utc);
    assert_eq!(actual.failing_route, expected.failing_route);
    assert_eq!(actual.error_rate_pct, expected.error_rate_pct);
    assert_eq!(actual.metadata, expected.metadata);
}

fn assert_reports_equal(actual: &IncidentReport, expected: &IncidentReport) {
    assert_eq!(actual.incident_id, expected.incident_id);
    assert_alerts_equal(&actual.alert, &expected.alert);
    assert_eq!(actual.selected_snapshot_id, expected.selected_snapshot_id);
    assert_eq!(actual.repro_fork_id, expected.repro_fork_id);
    assert_eq!(actual.status, expected.status);
    assert_eq!(actual.failing_exchange_ids, expected.failing_exchange_ids);
    assert_eq!(actual.before_5xx_count, expected.before_5xx_count);
    assert_eq!(actual.after_5xx_count, expected.after_5xx_count);
    assert_eq!(actual.proven_fix_commit, expected.proven_fix_commit);
    assert_eq!(actual.receipt_id, expected.receipt_id);
    assert_eq!(actual.pr_title, expected.pr_title);
    assert_eq!(actual.pr_body_markdown, expected.pr_body_markdown);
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

// ===========================================================================
// 1. IncidentStore (SQLite WAL) & Golden Snapshot Selector State Machine
// ===========================================================================

#[derive(Debug, Clone)]
enum StoreSelectorAction {
    RegisterSnapshot {
        snap_slot: usize,
        service_idx: usize,
        ts_offset_secs: i64,
        commit_suffix: u32,
    },
    SelectSnapshot {
        incident_ts_offset_secs: i64,
        margin_secs: i64,
    },
    SaveIncidentReport {
        id_slot: usize,
        service_idx: usize,
        source: AlertSource,
        status: IncidentReproStatus,
        ts_offset_secs: i64,
        before_5xx_count: usize,
    },
    UpdateIncidentReport {
        id_slot: usize,
        status: IncidentReproStatus,
        after_5xx_count: Option<usize>,
        proven_commit_suffix: Option<u32>,
    },
    GetReport {
        id_slot: usize,
    },
    ListReports {
        limit: usize,
    },
    ListSnapshots,
    ReloadStore,
}

fn arb_store_selector_action() -> impl Strategy<Value = StoreSelectorAction> {
    prop_oneof![
        5 => (0..SNAPSHOT_SLOTS, 0..SERVICES.len(), -3_600i64..=3_600i64, any::<u32>())
            .prop_map(|(snap_slot, service_idx, ts_offset_secs, commit_suffix)| {
                StoreSelectorAction::RegisterSnapshot {
                    snap_slot,
                    service_idx,
                    ts_offset_secs,
                    commit_suffix,
                }
            }),
        5 => (-4_000i64..=4_000i64, -30i64..=1_800i64)
            .prop_map(|(incident_ts_offset_secs, margin_secs)| {
                StoreSelectorAction::SelectSnapshot {
                    incident_ts_offset_secs,
                    margin_secs,
                }
            }),
        4 => (
            0..INCIDENT_SLOTS,
            0..SERVICES.len(),
            arb_alert_source(),
            arb_repro_status(),
            -3_600i64..=3_600i64,
            0usize..=12usize,
        )
            .prop_map(
                |(id_slot, service_idx, source, status, ts_offset_secs, before_5xx_count)| {
                    StoreSelectorAction::SaveIncidentReport {
                        id_slot,
                        service_idx,
                        source,
                        status,
                        ts_offset_secs,
                        before_5xx_count,
                    }
                },
            ),
        4 => (
            0..INCIDENT_SLOTS,
            arb_repro_status(),
            proptest::option::of(0usize..=5usize),
            proptest::option::of(any::<u32>()),
        )
            .prop_map(
                |(id_slot, status, after_5xx_count, proven_commit_suffix)| {
                    StoreSelectorAction::UpdateIncidentReport {
                        id_slot,
                        status,
                        after_5xx_count,
                        proven_commit_suffix,
                    }
                },
            ),
        3 => (0..INCIDENT_SLOTS).prop_map(|id_slot| StoreSelectorAction::GetReport { id_slot }),
        3 => prop_oneof![Just(0usize), Just(1), Just(3), Just(8), Just(32)]
            .prop_map(|limit| StoreSelectorAction::ListReports { limit }),
        2 => Just(StoreSelectorAction::ListSnapshots),
        2 => Just(StoreSelectorAction::ReloadStore),
    ]
}

/// Independent reference model for `IncidentStore` + `select_pre_incident_snapshot`.
#[derive(Default)]
struct IncidentStoreOracle {
    snapshots: HashMap<String, GoldenSnapshotEntry>,
    /// Maps `incident_id` -> `(first_insert_rowid, IncidentReport)` mirroring SQLite
    /// `ON CONFLICT(incident_id) DO UPDATE` rowid preservation.
    incidents: HashMap<String, (u64, IncidentReport)>,
    next_rowid: u64,
}

impl IncidentStoreOracle {
    fn register_snapshot(&mut self, snap: GoldenSnapshotEntry) {
        self.snapshots.insert(snap.snapshot_id.clone(), snap);
    }

    fn list_snapshots(&self) -> Vec<GoldenSnapshotEntry> {
        let mut items: Vec<GoldenSnapshotEntry> = self.snapshots.values().cloned().collect();
        items.sort_by(|a, b| {
            let ta = parse_utc(&a.created_at_utc).timestamp_millis();
            let tb = parse_utc(&b.created_at_utc).timestamp_millis();
            ta.cmp(&tb).then_with(|| a.snapshot_id.cmp(&b.snapshot_id))
        });
        items
    }

    fn select_snapshot(
        &self,
        triggered_at: DateTime<Utc>,
        margin_secs: i64,
    ) -> Option<GoldenSnapshotEntry> {
        let effective_margin = Duration::seconds(margin_secs.max(0));
        let safe_cutoff = triggered_at - effective_margin;

        let mut before_margin: Vec<(DateTime<Utc>, &GoldenSnapshotEntry)> = Vec::new();
        let mut before_trigger: Vec<(DateTime<Utc>, &GoldenSnapshotEntry)> = Vec::new();

        for snap in self.snapshots.values() {
            let ts = parse_utc(&snap.created_at_utc);
            if ts <= safe_cutoff {
                before_margin.push((ts, snap));
            }
            if ts <= triggered_at {
                before_trigger.push((ts, snap));
            }
        }

        let pool = if !before_margin.is_empty() {
            &mut before_margin
        } else {
            &mut before_trigger
        };

        pool.sort_by(|(ts_a, sa), (ts_b, sb)| {
            ts_a.cmp(ts_b)
                .then_with(|| sa.snapshot_id.cmp(&sb.snapshot_id))
        });
        pool.last().map(|(_, s)| (*s).clone())
    }

    fn save_incident(&mut self, report: IncidentReport) {
        let id = report.incident_id.clone();
        if let Some((rowid, _)) = self.incidents.get(&id).cloned() {
            self.incidents.insert(id, (rowid, report));
        } else {
            self.next_rowid += 1;
            self.incidents.insert(id, (self.next_rowid, report));
        }
    }

    fn get_incident(&self, incident_id: &str) -> Option<IncidentReport> {
        self.incidents.get(incident_id).map(|(_, r)| r.clone())
    }

    fn list_incidents(&self, limit: usize) -> Vec<IncidentReport> {
        if limit == 0 {
            return Vec::new();
        }
        let mut entries: Vec<(i64, u64, IncidentReport)> = self
            .incidents
            .values()
            .map(|(rowid, rep)| {
                let ts_ms = parse_utc(&rep.alert.triggered_at_utc).timestamp_millis();
                (ts_ms, *rowid, rep.clone())
            })
            .collect();
        entries.sort_by(|(ta, ra, _), (tb, rb, _)| tb.cmp(ta).then_with(|| rb.cmp(ra)));
        entries
            .into_iter()
            .take(limit)
            .map(|(_, _, rep)| rep)
            .collect()
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(28))]

    #[test]
    fn mbt_incident_store_wal_and_golden_snapshot_selector(
        actions in proptest::collection::vec(arb_store_selector_action(), 1..=45)
    ) {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("incident_mbt.sqlite");

        let mut store = IncidentStore::open(&db_path).expect("open WAL IncidentStore");
        prop_assert_eq!(store.journal_mode().expect("journal_mode"), "wal");

        let mut oracle = IncidentStoreOracle::default();

        for action in actions {
            match action {
                StoreSelectorAction::RegisterSnapshot {
                    snap_slot,
                    service_idx,
                    ts_offset_secs,
                    commit_suffix,
                } => {
                    let service = SERVICES[service_idx];
                    let snap = GoldenSnapshotEntry {
                        snapshot_id: format!("snap-{snap_slot:02}"),
                        created_at_utc: format_rfc3339(ts_from_offset(ts_offset_secs)),
                        path: format!("/snapshots/{service}/snap-{snap_slot:02}"),
                        commit_sha: format!("{commit_suffix:040x}"),
                    };
                    store.register_snapshot(&snap).expect("register_snapshot");
                    oracle.register_snapshot(snap);
                }

                StoreSelectorAction::SelectSnapshot {
                    incident_ts_offset_secs,
                    margin_secs,
                } => {
                    let incident_dt = ts_from_offset(incident_ts_offset_secs);
                    let incident_ts = format_rfc3339(incident_dt);
                    let snapshots = store.list_snapshots().expect("list_snapshots");

                    let actual = select_pre_incident_snapshot(
                        &snapshots,
                        &incident_ts,
                        margin_secs,
                    )
                    .expect("select_pre_incident_snapshot");
                    let expected = oracle.select_snapshot(incident_dt, margin_secs);

                    match (actual, expected.as_ref()) {
                        (Some(a), Some(e)) => {
                            assert_snapshots_equal(a, e);
                            let sel_ts = parse_utc(&a.created_at_utc);
                            // Never select a snapshot created after the incident.
                            prop_assert!(sel_ts <= incident_dt);

                            let safe_cutoff = incident_dt - Duration::seconds(margin_secs.max(0));
                            let any_before_margin = snapshots
                                .iter()
                                .any(|s| parse_utc(&s.created_at_utc) <= safe_cutoff);
                            if any_before_margin {
                                prop_assert!(sel_ts <= safe_cutoff);
                            }
                        }
                        (None, None) => {
                            let any_before_trigger = snapshots
                                .iter()
                                .any(|s| parse_utc(&s.created_at_utc) <= incident_dt);
                            prop_assert!(!any_before_trigger);
                        }
                        (a, e) => {
                            prop_assert!(
                                false,
                                "snapshot selection mismatch: actual={a:?}, expected={e:?}"
                            );
                        }
                    }

                    // Order independence: reversing the snapshot slice must yield the exact same choice.
                    let mut reversed = snapshots.clone();
                    reversed.reverse();
                    let actual_rev = select_pre_incident_snapshot(
                        &reversed,
                        &incident_ts,
                        margin_secs,
                    )
                    .expect("select_pre_incident_snapshot reversed");
                    prop_assert_eq!(
                        actual.map(|s| s.snapshot_id.as_str()),
                        actual_rev.map(|s| s.snapshot_id.as_str())
                    );
                }

                StoreSelectorAction::SaveIncidentReport {
                    id_slot,
                    service_idx,
                    source,
                    status,
                    ts_offset_secs,
                    before_5xx_count,
                } => {
                    let incident_id = format!("INC-MBT-{id_slot:02}");
                    let service = SERVICES[service_idx].to_string();
                    let triggered_dt = ts_from_offset(ts_offset_secs);
                    let triggered_at_utc = format_rfc3339(triggered_dt);

                    let selected_snapshot_id = oracle
                        .select_snapshot(triggered_dt, 300)
                        .map(|s| s.snapshot_id);

                    let mut metadata = BTreeMap::new();
                    metadata.insert("slot".to_string(), id_slot.to_string());

                    let report = IncidentReport {
                        incident_id: incident_id.clone(),
                        alert: IncidentAlert {
                            incident_id: incident_id.clone(),
                            source,
                            service: service.clone(),
                            title: format!("{service} 5xx spike on slot {id_slot}"),
                            triggered_at_utc,
                            failing_route: Some(format!("/api/{service}/v1")),
                            error_rate_pct: Some(before_5xx_count as f64 * 2.5),
                            metadata,
                        },
                        selected_snapshot_id,
                        repro_fork_id: Some(format!("repro-mbt-{id_slot:02}")),
                        status,
                        failing_exchange_ids: (0..before_5xx_count)
                            .map(|i| format!("ex-{id_slot:02}-{i}"))
                            .collect(),
                        before_5xx_count,
                        after_5xx_count: (status == IncidentReproStatus::FixProven).then_some(0),
                        proven_fix_commit: (status == IncidentReproStatus::FixProven)
                            .then(|| format!("{id_slot:040x}")),
                        receipt_id: (status == IncidentReproStatus::FixProven)
                            .then(|| format!("rcpt-{id_slot:02}")),
                        pr_title: (status == IncidentReproStatus::FixProven)
                            .then(|| format!("Fix({service}): resolve {incident_id}")),
                        pr_body_markdown: None,
                    };

                    store.save_incident(&report).expect("save_incident");
                    oracle.save_incident(report.clone());

                    let fetched = store
                        .get_incident(&incident_id)
                        .expect("get_incident after save")
                        .expect("report must exist after save");
                    assert_reports_equal(&fetched, &report);
                }

                StoreSelectorAction::UpdateIncidentReport {
                    id_slot,
                    status,
                    after_5xx_count,
                    proven_commit_suffix,
                } => {
                    let incident_id = format!("INC-MBT-{id_slot:02}");
                    if let Some(mut existing) = oracle.get_incident(&incident_id) {
                        existing.status = status;
                        existing.after_5xx_count = after_5xx_count;
                        existing.proven_fix_commit =
                            proven_commit_suffix.map(|c| format!("{c:040x}"));
                        existing.receipt_id = (status == IncidentReproStatus::FixProven)
                            .then(|| format!("rcpt-upd-{id_slot:02}"));

                        store.save_incident(&existing).expect("update save_incident");
                        oracle.save_incident(existing.clone());

                        let fetched = store
                            .get_incident(&incident_id)
                            .expect("get_incident after update")
                            .expect("updated report must exist");
                        assert_reports_equal(&fetched, &existing);
                    } else {
                        let fetched = store
                            .get_incident(&incident_id)
                            .expect("get_incident absent");
                        prop_assert!(fetched.is_none());
                    }
                }

                StoreSelectorAction::GetReport { id_slot } => {
                    let incident_id = format!("INC-MBT-{id_slot:02}");
                    let actual = store.get_incident(&incident_id).expect("get_incident");
                    let expected = oracle.get_incident(&incident_id);
                    match (actual, expected) {
                        (Some(a), Some(e)) => assert_reports_equal(&a, &e),
                        (None, None) => {}
                        (a, e) => {
                            prop_assert!(false, "get_incident mismatch: actual={a:?}, expected={e:?}");
                        }
                    }
                }

                StoreSelectorAction::ListReports { limit } => {
                    let actual = store.list_incidents(limit).expect("list_incidents");
                    let expected = oracle.list_incidents(limit);
                    prop_assert_eq!(actual.len(), expected.len());
                    for (a, e) in actual.iter().zip(expected.iter()) {
                        assert_reports_equal(a, e);
                    }
                }

                StoreSelectorAction::ListSnapshots => {
                    let actual = store.list_snapshots().expect("list_snapshots");
                    let expected = oracle.list_snapshots();
                    prop_assert_eq!(actual.len(), expected.len());
                    for (a, e) in actual.iter().zip(expected.iter()) {
                        assert_snapshots_equal(a, e);
                    }
                }

                StoreSelectorAction::ReloadStore => {
                    drop(store);
                    store = IncidentStore::open(&db_path).expect("reopen WAL IncidentStore");
                    prop_assert_eq!(store.journal_mode().expect("journal_mode after reload"), "wal");

                    // Verify full snapshot catalog survived reload intact.
                    let actual_snaps = store.list_snapshots().expect("list_snapshots after reload");
                    let expected_snaps = oracle.list_snapshots();
                    prop_assert_eq!(actual_snaps.len(), expected_snaps.len());
                    for (a, e) in actual_snaps.iter().zip(expected_snaps.iter()) {
                        assert_snapshots_equal(a, e);
                    }

                    // Verify full incident table survived reload intact.
                    let actual_reps = store
                        .list_incidents(INCIDENT_SLOTS + 8)
                        .expect("list_incidents after reload");
                    let expected_reps = oracle.list_incidents(INCIDENT_SLOTS + 8);
                    prop_assert_eq!(actual_reps.len(), expected_reps.len());
                    for (a, e) in actual_reps.iter().zip(expected_reps.iter()) {
                        assert_reports_equal(a, e);
                    }
                }
            }
        }
    }
}

// ===========================================================================
// 2. Webhook Multi-Provider Normalization & Replay-Guard State Machine
// ===========================================================================

const WEBHOOK_SECRET: &[u8] = b"mf-incident-mbt-webhook-secret-key";
const WEBHOOK_MAX_SKEW_SECS: i64 = 300;

#[derive(Debug, Clone, Copy)]
enum TsFormat {
    UnixEpoch,
    Rfc3339Utc,
}

#[derive(Debug, Clone, Copy)]
enum SigFormat {
    V1Lower,
    Sha256Lower,
    RawHex,
    V1Upper,
    RotationList,
}

#[derive(Debug, Clone, Copy)]
enum TamperKind {
    FlipBodyByte,
    WrongSecret,
    CorruptSigHex,
    EmptySignature,
    InvalidTimestamp,
}

#[derive(Debug, Clone)]
enum WebhookAction {
    AdvanceClock {
        delta_secs: i64,
    },
    DeliverFresh {
        provider: AlertSource,
        use_hint: bool,
        service_idx: usize,
        /// Relative to current `now_epoch`: values in `[-300, 300]` are fresh; outside are expired/future-skewed.
        skew_offset: i64,
        ts_format: TsFormat,
        sig_format: SigFormat,
    },
    ReplayPrevious {
        history_idx: usize,
        ts_format: TsFormat,
        sig_format: SigFormat,
    },
    DeliverTampered {
        provider: AlertSource,
        service_idx: usize,
        tamper_kind: TamperKind,
    },
    DeliverDistinctSameTimestamp {
        provider: AlertSource,
        service_idx: usize,
    },
}

fn arb_ts_format() -> impl Strategy<Value = TsFormat> {
    prop_oneof![Just(TsFormat::UnixEpoch), Just(TsFormat::Rfc3339Utc)]
}

fn arb_sig_format() -> impl Strategy<Value = SigFormat> {
    prop_oneof![
        Just(SigFormat::V1Lower),
        Just(SigFormat::Sha256Lower),
        Just(SigFormat::RawHex),
        Just(SigFormat::V1Upper),
        Just(SigFormat::RotationList),
    ]
}

fn arb_tamper_kind() -> impl Strategy<Value = TamperKind> {
    prop_oneof![
        Just(TamperKind::FlipBodyByte),
        Just(TamperKind::WrongSecret),
        Just(TamperKind::CorruptSigHex),
        Just(TamperKind::EmptySignature),
        Just(TamperKind::InvalidTimestamp),
    ]
}

fn arb_webhook_action() -> impl Strategy<Value = WebhookAction> {
    prop_oneof![
        3 => (0i64..=180i64).prop_map(|delta_secs| WebhookAction::AdvanceClock { delta_secs }),
        6 => (
            arb_alert_source(),
            any::<bool>(),
            0..SERVICES.len(),
            prop_oneof![
                // Mostly within freshness window [-300, 300]
                4 => -300i64..=300i64,
                // Expired in the past
                1 => -900i64..=-301i64,
                // Too far in the future
                1 => 301i64..=900i64,
            ],
            arb_ts_format(),
            arb_sig_format(),
        )
            .prop_map(
                |(provider, use_hint, service_idx, skew_offset, ts_format, sig_format)| {
                    WebhookAction::DeliverFresh {
                        provider,
                        use_hint,
                        service_idx,
                        skew_offset,
                        ts_format,
                        sig_format,
                    }
                },
            ),
        5 => (0usize..32usize, arb_ts_format(), arb_sig_format())
            .prop_map(|(history_idx, ts_format, sig_format)| WebhookAction::ReplayPrevious {
                history_idx,
                ts_format,
                sig_format,
            }),
        4 => (arb_alert_source(), 0..SERVICES.len(), arb_tamper_kind())
            .prop_map(|(provider, service_idx, tamper_kind)| WebhookAction::DeliverTampered {
                provider,
                service_idx,
                tamper_kind,
            }),
        3 => (arb_alert_source(), 0..SERVICES.len())
            .prop_map(|(provider, service_idx)| WebhookAction::DeliverDistinctSameTimestamp {
                provider,
                service_idx,
            }),
    ]
}

fn compute_hmac_hex(secret: &[u8], body: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret).expect("valid hmac key");
    mac.update(body);
    hex::encode(mac.finalize().into_bytes())
}

fn format_sig_header(digest_hex: &str, fmt: SigFormat) -> String {
    match fmt {
        SigFormat::V1Lower => format!("v1={digest_hex}"),
        SigFormat::Sha256Lower => format!("sha256={digest_hex}"),
        SigFormat::RawHex => digest_hex.to_string(),
        SigFormat::V1Upper => format!("V1={}", digest_hex.to_ascii_uppercase()),
        SigFormat::RotationList => {
            format!("v1={}, v1={digest_hex}", "0".repeat(64))
        }
    }
}

fn format_ts_header(epoch_secs: i64, fmt: TsFormat) -> String {
    match fmt {
        TsFormat::UnixEpoch => epoch_secs.to_string(),
        TsFormat::Rfc3339Utc => {
            let dt = DateTime::<Utc>::from_timestamp(epoch_secs, 0).expect("valid ts");
            format_rfc3339(dt)
        }
    }
}

fn build_provider_payload(
    provider: AlertSource,
    incident_id: &str,
    service: &str,
    epoch_secs: i64,
) -> String {
    let dt = DateTime::<Utc>::from_timestamp(epoch_secs, 0).expect("valid ts");
    let ts_rfc3339 = format_rfc3339(dt);
    let title = format!("{service} alert {incident_id}");
    let route = format!("/v1/{service}/checkout");

    match provider {
        AlertSource::PagerDuty => serde_json::json!({
            "event": {
                "event_type": "incident.triggered",
                "occurred_at": ts_rfc3339,
                "data": {
                    "id": incident_id,
                    "title": title,
                    "urgency": "high",
                    "service": { "id": format!("SVC-{incident_id}"), "summary": service },
                    "custom_details": {
                        "failing_route": route,
                        "error_rate_pct": 12.5
                    }
                }
            }
        })
        .to_string(),
        AlertSource::Datadog => serde_json::json!({
            "alert_id": incident_id,
            "title": title,
            "last_updated": epoch_secs,
            "priority": "P1",
            "alert_transition": "Triggered",
            "tags": [
                format!("service:{service}"),
                format!("route:{route}"),
                "error_rate_pct:12.5"
            ]
        })
        .to_string(),
        AlertSource::OpenTelemetry => serde_json::json!({
            "incident_id": incident_id,
            "timestamp": ts_rfc3339,
            "severity_text": "ERROR",
            "title": title,
            "resource": { "service.name": service },
            "attributes": {
                "http.route": route,
                "error_rate_pct": 12.5
            }
        })
        .to_string(),
        AlertSource::Generic => serde_json::json!({
            "incident_id": incident_id,
            "source": "generic",
            "service": service,
            "title": title,
            "triggered_at_utc": ts_rfc3339,
            "failing_route": route,
            "error_rate_pct": 12.5,
            "metadata": { "mbt": "true" }
        })
        .to_string(),
    }
}

#[derive(Clone)]
struct RecordedDelivery {
    ts_epoch: i64,
    payload: String,
    digest_hex: String,
}

/// Independent reference model for `WebhookReplayGuard`.
struct WebhookReplayOracle {
    max_entries: usize,
    max_skew_secs: i64,
    /// Active entries keyed by `(canonical_ts_epoch, canonical_hmac_hex)`.
    active: HashMap<(i64, String), u64>,
    /// Ordered by `(ts_epoch, seq, digest_hex)` for earliest-expiry eviction.
    by_expiry: BTreeSet<(i64, u64, String)>,
    next_seq: u64,
}

impl WebhookReplayOracle {
    fn new(max_entries: usize, max_skew_secs: i64) -> Self {
        Self {
            max_entries: max_entries.max(1),
            max_skew_secs: max_skew_secs.max(0),
            active: HashMap::new(),
            by_expiry: BTreeSet::new(),
            next_seq: 0,
        }
    }

    fn verify_and_record(
        &mut self,
        ts_epoch: i64,
        digest_hex: &str,
        hmac_valid: bool,
        now_epoch: i64,
    ) -> bool {
        if !hmac_valid {
            return false;
        }
        if (now_epoch.saturating_sub(ts_epoch)).abs() > self.max_skew_secs {
            return false;
        }

        let cutoff = now_epoch.saturating_sub(self.max_skew_secs);
        while let Some((oldest_ts, _, _)) = self.by_expiry.first() {
            if *oldest_ts < cutoff {
                if let Some((expired_ts, _, expired_digest)) = self.by_expiry.pop_first() {
                    self.active.remove(&(expired_ts, expired_digest));
                }
            } else {
                break;
            }
        }

        let key = (ts_epoch, digest_hex.to_string());
        if self.active.contains_key(&key) {
            return false;
        }

        while self.active.len() >= self.max_entries {
            if let Some((evict_ts, _, evict_digest)) = self.by_expiry.pop_first() {
                self.active.remove(&(evict_ts, evict_digest));
            } else {
                break;
            }
        }

        let seq = self.next_seq;
        self.next_seq += 1;
        self.active.insert(key, seq);
        self.by_expiry
            .insert((ts_epoch, seq, digest_hex.to_string()));
        true
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn mbt_webhook_normalization_and_replay_guard_state_machine(
        capacity in 2usize..=10usize,
        actions in proptest::collection::vec(arb_webhook_action(), 1..=60),
    ) {
        let guard = WebhookReplayGuard::new(capacity);
        let mut oracle = WebhookReplayOracle::new(capacity, WEBHOOK_MAX_SKEW_SECS);
        let mut now_epoch = BASE_EPOCH_SECS;
        let mut delivery_counter: u64 = 0;
        let mut history: Vec<RecordedDelivery> = Vec::new();

        for action in actions {
            match action {
                WebhookAction::AdvanceClock { delta_secs } => {
                    now_epoch = now_epoch.saturating_add(delta_secs);
                }

                WebhookAction::DeliverFresh {
                    provider,
                    use_hint,
                    service_idx,
                    skew_offset,
                    ts_format,
                    sig_format,
                } => {
                    delivery_counter += 1;
                    let incident_id = format!("WH-MBT-{delivery_counter:04}");
                    let service = SERVICES[service_idx];
                    let ts_epoch = now_epoch + skew_offset;
                    let payload = build_provider_payload(provider, &incident_id, service, ts_epoch);
                    let digest_hex = compute_hmac_hex(WEBHOOK_SECRET, payload.as_bytes());
                    let ts_hdr = format_ts_header(ts_epoch, ts_format);
                    let sig_hdr = format_sig_header(&digest_hex, sig_format);

                    let actual = guard.verify_and_record(
                        WEBHOOK_SECRET,
                        &ts_hdr,
                        &sig_hdr,
                        payload.as_bytes(),
                        WEBHOOK_MAX_SKEW_SECS,
                        now_epoch,
                    );
                    let expected = oracle.verify_and_record(ts_epoch, &digest_hex, true, now_epoch);
                    prop_assert_eq!(actual, expected);

                    if actual {
                        // First valid fresh delivery must normalize identically with explicit hint and auto-detect.
                        let hint = use_hint.then_some(provider);
                        let parsed = parse_alert_webhook(hint, &payload)
                            .expect("accepted webhook must parse");
                        let autodetected = parse_alert_webhook(None, &payload)
                            .expect("accepted webhook must auto-detect");
                        assert_alerts_equal(&parsed, &autodetected);
                        prop_assert_eq!(parsed.source, provider);
                        prop_assert_eq!(parsed.incident_id, incident_id);
                        prop_assert_eq!(parsed.service, service);
                        prop_assert_eq!(
                            parse_utc(&parsed.triggered_at_utc).timestamp(),
                            ts_epoch
                        );

                        history.push(RecordedDelivery {
                            ts_epoch,
                            payload,
                            digest_hex,
                        });
                    }
                }

                WebhookAction::ReplayPrevious {
                    history_idx,
                    ts_format,
                    sig_format,
                } => {
                    if history.is_empty() {
                        continue;
                    }
                    let prev = &history[history_idx % history.len()];
                    let ts_hdr = format_ts_header(prev.ts_epoch, ts_format);
                    let sig_hdr = format_sig_header(&prev.digest_hex, sig_format);

                    let actual = guard.verify_and_record(
                        WEBHOOK_SECRET,
                        &ts_hdr,
                        &sig_hdr,
                        prev.payload.as_bytes(),
                        WEBHOOK_MAX_SKEW_SECS,
                        now_epoch,
                    );
                    let expected =
                        oracle.verify_and_record(prev.ts_epoch, &prev.digest_hex, true, now_epoch);
                    prop_assert_eq!(actual, expected);
                }

                WebhookAction::DeliverTampered {
                    provider,
                    service_idx,
                    tamper_kind,
                } => {
                    delivery_counter += 1;
                    let incident_id = format!("WH-TAMPER-{delivery_counter:04}");
                    let service = SERVICES[service_idx];
                    let ts_epoch = now_epoch;
                    let payload = build_provider_payload(provider, &incident_id, service, ts_epoch);
                    let digest_hex = compute_hmac_hex(WEBHOOK_SECRET, payload.as_bytes());

                    let mut body = payload.into_bytes();
                    let mut secret = WEBHOOK_SECRET.to_vec();
                    let mut ts_hdr = ts_epoch.to_string();
                    let mut sig_hdr = format!("v1={digest_hex}");

                    match tamper_kind {
                        TamperKind::FlipBodyByte => {
                            if let Some(b) = body.first_mut() {
                                *b ^= 0x01;
                            }
                        }
                        TamperKind::WrongSecret => {
                            secret[0] ^= 0xff;
                        }
                        TamperKind::CorruptSigHex => {
                            sig_hdr = format!("v1={}", "a".repeat(64));
                        }
                        TamperKind::EmptySignature => {
                            sig_hdr = String::new();
                        }
                        TamperKind::InvalidTimestamp => {
                            ts_hdr = "not-a-timestamp".to_string();
                        }
                    }

                    let actual = guard.verify_and_record(
                        &secret,
                        &ts_hdr,
                        &sig_hdr,
                        &body,
                        WEBHOOK_MAX_SKEW_SECS,
                        now_epoch,
                    );
                    prop_assert!(!actual, "tampered webhook must always be rejected");
                }

                WebhookAction::DeliverDistinctSameTimestamp {
                    provider,
                    service_idx,
                } => {
                    delivery_counter += 1;
                    let incident_id = format!("WH-SAME-TS-{delivery_counter:04}");
                    let service = SERVICES[service_idx];
                    // Reuse the most recent accepted delivery's timestamp if still fresh, else now_epoch.
                    let ts_epoch = history
                        .last()
                        .map(|h| h.ts_epoch)
                        .filter(|&ts| (now_epoch.saturating_sub(ts)).abs() <= WEBHOOK_MAX_SKEW_SECS)
                        .unwrap_or(now_epoch);

                    let payload = build_provider_payload(provider, &incident_id, service, ts_epoch);
                    let digest_hex = compute_hmac_hex(WEBHOOK_SECRET, payload.as_bytes());
                    let ts_hdr = ts_epoch.to_string();
                    let sig_hdr = format!("v1={digest_hex}");

                    let actual = guard.verify_and_record(
                        WEBHOOK_SECRET,
                        &ts_hdr,
                        &sig_hdr,
                        payload.as_bytes(),
                        WEBHOOK_MAX_SKEW_SECS,
                        now_epoch,
                    );
                    let expected = oracle.verify_and_record(ts_epoch, &digest_hex, true, now_epoch);
                    prop_assert!(actual, "distinct delivery ID at same fresh timestamp must be accepted");
                    prop_assert_eq!(actual, expected);

                    let parsed = parse_alert_webhook(Some(provider), &payload)
                        .expect("distinct delivery must parse");
                    prop_assert_eq!(parsed.incident_id, incident_id);

                    history.push(RecordedDelivery {
                        ts_epoch,
                        payload,
                        digest_hex,
                    });
                }
            }
        }
    }
}

// ===========================================================================
// 3. Targeted Regression Tests for Bugs Uncovered by MBT
// ===========================================================================

#[test]
fn regression_replay_guard_rejects_canonical_header_format_variants() {
    let guard = WebhookReplayGuard::new(16);
    let ts_epoch: i64 = 1_733_500_000; // 2024-12-06T15:46:40Z
    let body = br#"{"event":{"id":"evt-canon-1"}}"#;
    let digest_hex = compute_hmac_hex(WEBHOOK_SECRET, body);

    // First delivery accepted.
    assert!(guard.verify_and_record(
        WEBHOOK_SECRET,
        "1733500000",
        &format!("v1={digest_hex}"),
        body,
        300,
        ts_epoch + 10,
    ));

    // Replays using equivalent timestamp or signature header encodings MUST be rejected.
    let equivalent_variants = [
        ("2024-12-06T15:46:40Z", format!("v1={digest_hex}")),
        ("2024-12-06T15:46:40+00:00", format!("v1={digest_hex}")),
        ("1733500000", format!("sha256={digest_hex}")),
        ("1733500000", digest_hex.clone()),
        (
            "1733500000",
            format!("V1={}", digest_hex.to_ascii_uppercase()),
        ),
        (
            "1733500000",
            format!("v1={}, v1={digest_hex}", "0".repeat(64)),
        ),
    ];

    for (ts_hdr, sig_hdr) in equivalent_variants {
        assert!(
            !guard.verify_and_record(WEBHOOK_SECRET, ts_hdr, &sig_hdr, body, 300, ts_epoch + 20,),
            "canonical replay with ts=`{ts_hdr}` sig=`{sig_hdr}` must be rejected"
        );
    }
}

#[test]
fn regression_replay_guard_out_of_order_timestamps_do_not_evict_fresh_entries() {
    let guard = WebhookReplayGuard::new(2);
    let body_a = br#"{"event":{"id":"A"}}"#;
    let body_b = br#"{"event":{"id":"B"}}"#;
    let body_c = br#"{"event":{"id":"C"}}"#;
    let sig_a = format!("v1={}", compute_hmac_hex(WEBHOOK_SECRET, body_a));
    let sig_b = format!("v1={}", compute_hmac_hex(WEBHOOK_SECRET, body_b));
    let sig_c = format!("v1={}", compute_hmac_hex(WEBHOOK_SECRET, body_c));

    // At now=1000 (max_skew=300), accept A (ts=1050) then older-timestamp B (ts=950).
    assert!(guard.verify_and_record(WEBHOOK_SECRET, "1050", &sig_a, body_a, 300, 1000));
    assert!(guard.verify_and_record(WEBHOOK_SECRET, "950", &sig_b, body_b, 300, 1000));

    // At now=1300 (cutoff=1000), B (ts=950) is expired while A (ts=1050) is still fresh.
    // Accepting C (ts=1300) must purge expired B rather than evicting fresh A.
    assert!(guard.verify_and_record(WEBHOOK_SECRET, "1300", &sig_c, body_c, 300, 1300));

    // Replaying still-fresh A at now=1300 MUST be rejected!
    assert!(
        !guard.verify_and_record(WEBHOOK_SECRET, "1050", &sig_a, body_a, 300, 1300),
        "fresh delivery A must not have been evicted by expired delivery B"
    );
}
