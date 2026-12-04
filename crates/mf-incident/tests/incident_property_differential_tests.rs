use chrono::{DateTime, Duration, SecondsFormat, Utc};
use hmac::{Hmac, Mac};
use mf_incident::{parse_alert_webhook, select_pre_incident_snapshot, verify_webhook_hmac};
use mf_protocol::{AlertSource, GoldenSnapshotEntry, IncidentAlert};
use proptest::prelude::*;
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

fn arb_non_empty_id() -> impl Strategy<Value = String> {
    "[A-Za-z][A-Za-z0-9_-]{1,18}".prop_map(|s| s)
}

fn arb_service_name() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9-]{1,16}".prop_map(|s| s)
}

fn arb_title() -> impl Strategy<Value = String> {
    "[A-Za-z][A-Za-z0-9 _:-]{2,32}".prop_map(|s| s)
}

fn arb_route() -> impl Strategy<Value = String> {
    "/[a-z][a-z0-9/_-]{1,20}".prop_map(|s| s)
}

fn arb_utc_timestamp() -> impl Strategy<Value = DateTime<Utc>> {
    // 2024-01-01T00:00:00Z .. 2028-01-01T00:00:00Z
    (1_704_067_200i64..1_830_297_600i64)
        .prop_map(|secs| DateTime::<Utc>::from_timestamp(secs, 0).expect("valid utc ts"))
}

fn format_rfc3339(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn build_pagerduty_payload(
    id: &str,
    service: &str,
    title: &str,
    ts: &str,
    route: Option<&str>,
    err_rate: Option<f64>,
) -> String {
    let mut data = serde_json::json!({
        "id": id,
        "title": title,
        "urgency": "high",
        "service": {
            "id": format!("SVC-{id}"),
            "summary": service,
        },
        "custom_details": {}
    });
    if let Some(r) = route {
        data["custom_details"]["failing_route"] = serde_json::Value::String(r.to_string());
    }
    if let Some(rate) = err_rate {
        data["custom_details"]["error_rate_pct"] = serde_json::json!(rate);
    }
    serde_json::json!({
        "event": {
            "event_type": "incident.triggered",
            "occurred_at": ts,
            "data": data,
        }
    })
    .to_string()
}

fn build_datadog_payload(
    id: &str,
    service: &str,
    title: &str,
    ts_epoch_secs: i64,
    route: Option<&str>,
    err_rate: Option<f64>,
) -> String {
    let mut tags = vec![format!("service:{service}"), "env:production".to_string()];
    if let Some(r) = route {
        tags.push(format!("route:{r}"));
    }
    if let Some(rate) = err_rate {
        tags.push(format!("error_rate_pct:{rate}"));
    }
    serde_json::json!({
        "alert_id": id,
        "title": title,
        "last_updated": ts_epoch_secs,
        "priority": "P1",
        "alert_transition": "Triggered",
        "tags": tags,
    })
    .to_string()
}

fn build_otel_payload(
    id: &str,
    service: &str,
    title: Option<&str>,
    ts: &str,
    route: Option<&str>,
    err_rate: Option<f64>,
) -> String {
    let mut obj = serde_json::json!({
        "incident_id": id,
        "timestamp": ts,
        "severity_text": "ERROR",
        "resource": {
            "service.name": service,
        },
        "attributes": {}
    });
    if let Some(t) = title {
        obj["title"] = serde_json::Value::String(t.to_string());
    }
    if let Some(r) = route {
        obj["attributes"]["http.route"] = serde_json::Value::String(r.to_string());
    }
    if let Some(rate) = err_rate {
        obj["attributes"]["error_rate_pct"] = serde_json::json!(rate);
    }
    obj.to_string()
}

fn build_generic_payload(
    id: &str,
    service: &str,
    title: &str,
    ts: &str,
    route: Option<&str>,
    err_rate: Option<f64>,
) -> String {
    let mut obj = serde_json::json!({
        "incident_id": id,
        "source": "generic",
        "service": service,
        "title": title,
        "triggered_at_utc": ts,
        "metadata": { "origin": "proptest" }
    });
    if let Some(r) = route {
        obj["failing_route"] = serde_json::Value::String(r.to_string());
    }
    if let Some(rate) = err_rate {
        obj["error_rate_pct"] = serde_json::json!(rate);
    }
    obj.to_string()
}

fn assert_alerts_equal(a: &IncidentAlert, b: &IncidentAlert) {
    assert_eq!(a.incident_id, b.incident_id);
    assert_eq!(a.source, b.source);
    assert_eq!(a.service, b.service);
    assert_eq!(a.title, b.title);
    assert_eq!(a.triggered_at_utc, b.triggered_at_utc);
    assert_eq!(a.failing_route, b.failing_route);
    assert_eq!(a.error_rate_pct, b.error_rate_pct);
    assert_eq!(a.metadata, b.metadata);
}

/// Independent reference oracle for pre-incident golden snapshot selection.
fn reference_select_snapshot(
    snapshots: &[GoldenSnapshotEntry],
    triggered_at: DateTime<Utc>,
    safety_margin_secs: i64,
) -> Option<&GoldenSnapshotEntry> {
    let effective_margin = Duration::seconds(safety_margin_secs.max(0));
    let safe_cutoff = triggered_at - effective_margin;

    let mut before_margin: Vec<(DateTime<Utc>, &GoldenSnapshotEntry)> = Vec::new();
    let mut before_trigger: Vec<(DateTime<Utc>, &GoldenSnapshotEntry)> = Vec::new();

    for snap in snapshots {
        let ts = DateTime::parse_from_rfc3339(snap.created_at_utc.trim())
            .expect("valid snap ts")
            .with_timezone(&Utc);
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

    pool.sort_by(|(ts_a, s_a), (ts_b, s_b)| {
        ts_a.cmp(ts_b)
            .then_with(|| s_a.snapshot_id.cmp(&s_b.snapshot_id))
    });
    pool.last().map(|(_, s)| *s)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    // -----------------------------------------------------------------------
    // 1. Webhook Normalization Properties & Auto-Detection Differential Parity
    // -----------------------------------------------------------------------

    #[test]
    fn prop_webhook_normalization_and_autodetect_parity_pagerduty(
        id in arb_non_empty_id(),
        service in arb_service_name(),
        title in arb_title(),
        ts in arb_utc_timestamp(),
        route in proptest::option::of(arb_route()),
        err_pct in proptest::option::of((0u32..=1000u32).prop_map(|n| f64::from(n) * 0.1)),
    ) {
        let ts_str = format_rfc3339(ts);
        let payload = build_pagerduty_payload(&id, &service, &title, &ts_str, route.as_deref(), err_pct);

        let explicit = parse_alert_webhook(Some(AlertSource::PagerDuty), &payload)
            .expect("explicit PagerDuty parse");
        let autodetected = parse_alert_webhook(None, &payload)
            .expect("auto-detected PagerDuty parse");

        assert_alerts_equal(&explicit, &autodetected);
        prop_assert_eq!(explicit.source, AlertSource::PagerDuty);
        prop_assert!(!explicit.incident_id.is_empty());
        prop_assert!(!explicit.service.is_empty());
        prop_assert!(!explicit.title.is_empty());
        prop_assert!(DateTime::parse_from_rfc3339(&explicit.triggered_at_utc).is_ok());
    }

    #[test]
    fn prop_webhook_normalization_and_autodetect_parity_datadog(
        id in arb_non_empty_id(),
        service in arb_service_name(),
        title in arb_title(),
        ts in arb_utc_timestamp(),
        route in proptest::option::of(arb_route()),
        err_pct in proptest::option::of((0u32..=1000u32).prop_map(|n| f64::from(n) * 0.1)),
    ) {
        let payload = build_datadog_payload(&id, &service, &title, ts.timestamp(), route.as_deref(), err_pct);

        let explicit = parse_alert_webhook(Some(AlertSource::Datadog), &payload)
            .expect("explicit Datadog parse");
        let autodetected = parse_alert_webhook(None, &payload)
            .expect("auto-detected Datadog parse");

        assert_alerts_equal(&explicit, &autodetected);
        prop_assert_eq!(explicit.source, AlertSource::Datadog);
        prop_assert!(!explicit.incident_id.is_empty());
        prop_assert!(!explicit.service.is_empty());
        prop_assert!(!explicit.title.is_empty());
        prop_assert!(DateTime::parse_from_rfc3339(&explicit.triggered_at_utc).is_ok());
    }

    #[test]
    fn prop_webhook_normalization_and_autodetect_parity_otel(
        id in arb_non_empty_id(),
        service in arb_service_name(),
        title in proptest::option::of(arb_title()),
        ts in arb_utc_timestamp(),
        route in proptest::option::of(arb_route()),
        err_pct in proptest::option::of((0u32..=1000u32).prop_map(|n| f64::from(n) * 0.1)),
    ) {
        let ts_str = format_rfc3339(ts);
        let payload = build_otel_payload(&id, &service, title.as_deref(), &ts_str, route.as_deref(), err_pct);

        let explicit = parse_alert_webhook(Some(AlertSource::OpenTelemetry), &payload)
            .expect("explicit OTel parse");
        let autodetected = parse_alert_webhook(None, &payload)
            .expect("auto-detected OTel parse");

        assert_alerts_equal(&explicit, &autodetected);
        prop_assert_eq!(explicit.source, AlertSource::OpenTelemetry);
        prop_assert!(!explicit.incident_id.is_empty());
        prop_assert!(!explicit.service.is_empty());
        prop_assert!(!explicit.title.is_empty());
        prop_assert!(DateTime::parse_from_rfc3339(&explicit.triggered_at_utc).is_ok());
    }

    #[test]
    fn prop_webhook_normalization_and_autodetect_parity_generic(
        id in arb_non_empty_id(),
        service in arb_service_name(),
        title in arb_title(),
        ts in arb_utc_timestamp(),
        route in proptest::option::of(arb_route()),
        err_pct in proptest::option::of((0u32..=1000u32).prop_map(|n| f64::from(n) * 0.1)),
    ) {
        let ts_str = format_rfc3339(ts);
        let payload = build_generic_payload(&id, &service, &title, &ts_str, route.as_deref(), err_pct);

        let explicit = parse_alert_webhook(Some(AlertSource::Generic), &payload)
            .expect("explicit Generic parse");
        let autodetected = parse_alert_webhook(None, &payload)
            .expect("auto-detected Generic parse");

        assert_alerts_equal(&explicit, &autodetected);
        prop_assert_eq!(explicit.source, AlertSource::Generic);
        prop_assert!(!explicit.incident_id.is_empty());
        prop_assert!(!explicit.service.is_empty());
        prop_assert!(!explicit.title.is_empty());
        prop_assert!(DateTime::parse_from_rfc3339(&explicit.triggered_at_utc).is_ok());
    }

    #[test]
    fn prop_parse_alert_webhook_never_panics_on_arbitrary_input(raw in "\\PC{0,256}") {
        for hint in [
            None,
            Some(AlertSource::PagerDuty),
            Some(AlertSource::Datadog),
            Some(AlertSource::OpenTelemetry),
            Some(AlertSource::Generic),
        ] {
            if let Ok(alert) = parse_alert_webhook(hint, &raw) {
                prop_assert!(!alert.incident_id.is_empty());
                prop_assert!(!alert.service.is_empty());
                prop_assert!(!alert.title.is_empty());
                prop_assert!(DateTime::parse_from_rfc3339(&alert.triggered_at_utc).is_ok());
            }
        }
    }

    // -----------------------------------------------------------------------
    // 2. Pre-Incident Golden Snapshot Selection Invariants & Oracle Parity
    // -----------------------------------------------------------------------

    #[test]
    fn prop_select_pre_incident_snapshot_invariants_and_oracle_parity(
        triggered_at in arb_utc_timestamp(),
        margin_secs in -60i64..=3_600i64,
        offsets_secs in proptest::collection::vec(-7_200i64..=7_200i64, 0..=16),
    ) {
        let snapshots: Vec<GoldenSnapshotEntry> = offsets_secs
            .iter()
            .enumerate()
            .map(|(idx, &off)| {
                let ts = triggered_at + Duration::seconds(off);
                GoldenSnapshotEntry {
                    snapshot_id: format!("snap-{idx:03}"),
                    created_at_utc: format_rfc3339(ts),
                    path: format!("/snapshots/snap-{idx:03}"),
                    commit_sha: format!("{idx:040x}"),
                }
            })
            .collect();

        let triggered_str = format_rfc3339(triggered_at);
        let actual = select_pre_incident_snapshot(&snapshots, &triggered_str, margin_secs)
            .expect("select snapshot");
        let expected = reference_select_snapshot(&snapshots, triggered_at, margin_secs);

        prop_assert_eq!(
            actual.map(|s| s.snapshot_id.as_str()),
            expected.map(|s| s.snapshot_id.as_str())
        );

        let safe_cutoff = triggered_at - Duration::seconds(margin_secs.max(0));
        let has_strict_pre_margin = offsets_secs
            .iter()
            .any(|&off| triggered_at + Duration::seconds(off) < safe_cutoff);
        let has_any_pre_trigger = offsets_secs
            .iter()
            .any(|&off| triggered_at + Duration::seconds(off) <= triggered_at);

        if let Some(selected) = actual {
            let sel_ts = DateTime::parse_from_rfc3339(&selected.created_at_utc)
                .expect("valid selected ts")
                .with_timezone(&Utc);
            // NEVER selects a snapshot created strictly after the incident.
            prop_assert!(sel_ts <= triggered_at);
            // Whenever any snapshot precedes the margin cutoff, selected MUST also precede/equal cutoff.
            if has_strict_pre_margin {
                prop_assert!(sel_ts <= safe_cutoff);
            }
        } else {
            // Only returns None when no snapshot exists at or before triggered_at.
            prop_assert!(!has_any_pre_trigger);
        }

        // Permutation invariance: reversing snapshot input order picks the exact same snapshot.
        let mut reversed = snapshots.clone();
        reversed.reverse();
        let actual_rev = select_pre_incident_snapshot(&reversed, &triggered_str, margin_secs)
            .expect("select reversed");
        prop_assert_eq!(
            actual.map(|s| s.snapshot_id.as_str()),
            actual_rev.map(|s| s.snapshot_id.as_str())
        );
    }

    // -----------------------------------------------------------------------
    // 3. Webhook HMAC-SHA256 Tamper Resistance Property
    // -----------------------------------------------------------------------

    #[test]
    fn prop_webhook_hmac_verification_and_tamper_rejection(
        secret in proptest::collection::vec(1u8..=255u8, 8..=48),
        body in proptest::collection::vec(any::<u8>(), 1..=128),
        flip_idx in any::<usize>(),
        flip_mask in 1u8..=255u8,
    ) {
        let mut mac = HmacSha256::new_from_slice(&secret).expect("valid hmac key");
        mac.update(&body);
        let digest_hex = hex::encode(mac.finalize().into_bytes());

        let v1_hdr = format!("v1={digest_hex}");
        let sha256_hdr = format!("sha256={digest_hex}");
        prop_assert!(verify_webhook_hmac(&secret, &v1_hdr, &body));
        prop_assert!(verify_webhook_hmac(&secret, &sha256_hdr, &body));
        prop_assert!(verify_webhook_hmac(&secret, &digest_hex, &body));

        let mut tampered_body = body.clone();
        let idx = flip_idx % tampered_body.len();
        tampered_body[idx] ^= flip_mask;
        prop_assert!(!verify_webhook_hmac(&secret, &v1_hdr, &tampered_body));

        let mut tampered_secret = secret.clone();
        let s_idx = flip_idx % tampered_secret.len();
        tampered_secret[s_idx] ^= flip_mask;
        prop_assert!(!verify_webhook_hmac(&tampered_secret, &v1_hdr, &body));
    }
}
