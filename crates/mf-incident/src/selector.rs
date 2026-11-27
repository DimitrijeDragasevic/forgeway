//! Pre-incident Golden Snapshot selector with configurable safety margin.

use chrono::{DateTime, Duration, Utc};
use mf_protocol::GoldenSnapshotEntry;

use crate::IncidentError;

/// Selects the best pre-incident [`GoldenSnapshotEntry`] for reproducing an alert
/// triggered at `triggered_at_utc`.
///
/// Selection rules:
/// 1. Parses `triggered_at_utc` and every snapshot's `created_at_utc` as RFC3339 timestamps.
/// 2. Prefers the **most recent** snapshot satisfying
///    `created_at <= triggered_at - safety_margin_secs`.
/// 3. If no snapshot precedes the safety margin cutoff, falls back to the **most recent**
///    snapshot satisfying `created_at <= triggered_at`.
/// 4. Returns `Ok(None)` when `snapshots` is empty or every snapshot was created strictly
///    after `triggered_at`.
pub fn select_pre_incident_snapshot<'a>(
    snapshots: &'a [GoldenSnapshotEntry],
    triggered_at_utc: &str,
    safety_margin_secs: i64,
) -> Result<Option<&'a GoldenSnapshotEntry>, IncidentError> {
    let triggered_at = parse_utc_rfc3339(triggered_at_utc)?;

    if snapshots.is_empty() {
        return Ok(None);
    }

    let margin = Duration::seconds(safety_margin_secs.max(0));
    let safe_cutoff = triggered_at - margin;

    let mut parsed = Vec::with_capacity(snapshots.len());
    for snap in snapshots {
        let created_at = parse_utc_rfc3339(&snap.created_at_utc)?;
        parsed.push((created_at, snap));
    }

    let best_before_margin = parsed
        .iter()
        .filter(|(ts, _)| *ts <= safe_cutoff)
        .max_by(|(ts_a, snap_a), (ts_b, snap_b)| {
            ts_a.cmp(ts_b)
                .then_with(|| snap_a.snapshot_id.cmp(&snap_b.snapshot_id))
        })
        .map(|(_, snap)| *snap);

    if best_before_margin.is_some() {
        return Ok(best_before_margin);
    }

    let fallback_before_trigger = parsed
        .iter()
        .filter(|(ts, _)| *ts <= triggered_at)
        .max_by(|(ts_a, snap_a), (ts_b, snap_b)| {
            ts_a.cmp(ts_b)
                .then_with(|| snap_a.snapshot_id.cmp(&snap_b.snapshot_id))
        })
        .map(|(_, snap)| *snap);

    Ok(fallback_before_trigger)
}

fn parse_utc_rfc3339(raw: &str) -> Result<DateTime<Utc>, IncidentError> {
    DateTime::parse_from_rfc3339(raw.trim())
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| IncidentError::InvalidTimestamp {
            timestamp: raw.to_string(),
            reason: e.to_string(),
        })
}
