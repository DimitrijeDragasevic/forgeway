//! Persistent SQLite WAL Alarms Engine (`AlarmStore` & `AlarmEngine`), on-call schedules,
//! unacknowledged escalation, CLI warning banner formatting, and `mf_protocol::IncidentAlert`
//! bridging (`product-plan.md §2, §3.8`).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use chrono::{DateTime, Utc};
use mf_protocol::{now_utc_rfc3339, sha256_hex, AlertSource, IncidentAlert, RiskLevel};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::observability::SloAlertRule;
use crate::store::TelemetryStore;
use crate::TelemetryError;

static ALARM_SEQ: AtomicU64 = AtomicU64::new(1);

/// Lifecycle state of an [`ActiveAlarm`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlarmState {
    Firing,
    Acknowledged,
    Resolved,
}

impl AlarmState {
    fn as_str(self) -> &'static str {
        match self {
            AlarmState::Firing => "firing",
            AlarmState::Acknowledged => "acknowledged",
            AlarmState::Resolved => "resolved",
        }
    }
}

/// Active or historical alarm record persisted in `AlarmStore`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActiveAlarm {
    pub alarm_id: String,
    pub rule_id: String,
    pub service: String,
    pub severity: RiskLevel,
    pub state: AlarmState,
    pub title: String,
    pub summary: String,
    pub error_rate: f64,
    pub p99_ms: f64,
    pub failing_route: Option<String>,
    pub triggered_at_utc: String,
    pub acknowledged_by: Option<String>,
    pub acknowledged_at_utc: Option<String>,
    pub escalation_level: u32,
    pub assigned_oncall: Option<String>,
}

/// Primary/secondary on-call rotation and escalation timeout for a service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OncallSchedule {
    pub schedule_id: String,
    pub service: String,
    pub primary_actor: String,
    pub secondary_actor: String,
    pub escalate_after_secs: u64,
}

/// Thread-safe SQLite WAL persistence store for `alarms` and `oncall_schedules`.
pub struct AlarmStore {
    conn: Mutex<Connection>,
}

impl std::fmt::Debug for AlarmStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AlarmStore").finish_non_exhaustive()
    }
}

impl AlarmStore {
    /// Opens (or creates) a persistent SQLite WAL alarm store at `path`.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, TelemetryError> {
        let path_ref = path.as_ref();
        if let Some(parent) = path_ref.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path_ref)?;
        Self::from_connection(conn)
    }

    /// Opens an ephemeral in-memory SQLite alarm store.
    pub fn open_in_memory() -> Result<Self, TelemetryError> {
        let conn = Connection::open_in_memory()?;
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> Result<Self, TelemetryError> {
        conn.busy_timeout(Duration::from_millis(5_000))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;

             CREATE TABLE IF NOT EXISTS oncall_schedules (
                 schedule_id         TEXT PRIMARY KEY,
                 service             TEXT NOT NULL UNIQUE,
                 primary_actor       TEXT NOT NULL,
                 secondary_actor     TEXT NOT NULL,
                 escalate_after_secs INTEGER NOT NULL,
                 payload_json        TEXT NOT NULL
             );

             CREATE TABLE IF NOT EXISTS alarms (
                 alarm_id           TEXT PRIMARY KEY,
                 rule_id            TEXT NOT NULL,
                 service            TEXT NOT NULL,
                 state              TEXT NOT NULL,
                 triggered_at_utc   TEXT NOT NULL,
                 triggered_epoch_s  INTEGER NOT NULL,
                 escalation_level   INTEGER NOT NULL,
                 assigned_oncall    TEXT,
                 payload_json       TEXT NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_alarms_rule_state
                 ON alarms(rule_id, state);

             CREATE INDEX IF NOT EXISTS idx_alarms_state_triggered
                 ON alarms(state, triggered_epoch_s DESC);",
        )?;

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock_conn(&self) -> Result<MutexGuard<'_, Connection>, TelemetryError> {
        self.conn
            .lock()
            .map_err(|e| TelemetryError::LockPoisoned(e.to_string()))
    }

    /// Queries the active SQLite `journal_mode` (`"wal"` for file-backed stores).
    pub fn journal_mode(&self) -> Result<String, TelemetryError> {
        let conn = self.lock_conn()?;
        let mode: String = conn.query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
        Ok(mode.to_ascii_lowercase())
    }

    /// Inserts or updates an [`OncallSchedule`] keyed by `schedule_id` / `service`.
    pub fn upsert_schedule(&self, schedule: &OncallSchedule) -> Result<(), TelemetryError> {
        if schedule.schedule_id.trim().is_empty()
            || schedule.service.trim().is_empty()
            || schedule.primary_actor.trim().is_empty()
            || schedule.secondary_actor.trim().is_empty()
        {
            return Err(TelemetryError::InvalidInput(
                "oncall schedule fields must not be empty".to_string(),
            ));
        }

        let payload_json = serde_json::to_string(schedule)?;
        let escalate_i64 = i64::try_from(schedule.escalate_after_secs).unwrap_or(i64::MAX);
        let conn = self.lock_conn()?;
        conn.execute(
            "DELETE FROM oncall_schedules WHERE service = ?1 AND schedule_id != ?2",
            params![schedule.service.trim(), schedule.schedule_id.trim()],
        )?;
        conn.execute(
            "INSERT INTO oncall_schedules (
                 schedule_id,
                 service,
                 primary_actor,
                 secondary_actor,
                 escalate_after_secs,
                 payload_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(schedule_id) DO UPDATE SET
                 service             = excluded.service,
                 primary_actor       = excluded.primary_actor,
                 secondary_actor     = excluded.secondary_actor,
                 escalate_after_secs = excluded.escalate_after_secs,
                 payload_json        = excluded.payload_json",
            params![
                schedule.schedule_id.trim(),
                schedule.service.trim(),
                schedule.primary_actor.trim(),
                schedule.secondary_actor.trim(),
                escalate_i64,
                payload_json,
            ],
        )?;
        Ok(())
    }

    /// Retrieves the [`OncallSchedule`] configured for `service`, if any.
    pub fn get_schedule_for_service(
        &self,
        service: &str,
    ) -> Result<Option<OncallSchedule>, TelemetryError> {
        let conn = self.lock_conn()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM oncall_schedules WHERE service = ?1",
                params![service.trim()],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(json) => Ok(Some(serde_json::from_str(&json)?)),
            None => Ok(None),
        }
    }

    /// Lists all configured [`OncallSchedule`] entries ordered by service name.
    pub fn list_schedules(&self) -> Result<Vec<OncallSchedule>, TelemetryError> {
        let conn = self.lock_conn()?;
        let mut stmt =
            conn.prepare("SELECT payload_json FROM oncall_schedules ORDER BY service ASC")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(serde_json::from_str(&row?)?);
        }
        Ok(out)
    }

    /// Persists or updates an [`ActiveAlarm`] by `alarm_id`.
    pub fn save_alarm(&self, alarm: &ActiveAlarm) -> Result<(), TelemetryError> {
        let triggered_epoch_s = parse_epoch_secs_lossy(&alarm.triggered_at_utc);
        let payload_json = serde_json::to_string(alarm)?;
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO alarms (
                 alarm_id,
                 rule_id,
                 service,
                 state,
                 triggered_at_utc,
                 triggered_epoch_s,
                 escalation_level,
                 assigned_oncall,
                 payload_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(alarm_id) DO UPDATE SET
                 rule_id           = excluded.rule_id,
                 service           = excluded.service,
                 state             = excluded.state,
                 triggered_at_utc  = excluded.triggered_at_utc,
                 triggered_epoch_s = excluded.triggered_epoch_s,
                 escalation_level  = excluded.escalation_level,
                 assigned_oncall   = excluded.assigned_oncall,
                 payload_json      = excluded.payload_json",
            params![
                alarm.alarm_id,
                alarm.rule_id,
                alarm.service,
                alarm.state.as_str(),
                alarm.triggered_at_utc,
                triggered_epoch_s,
                i64::from(alarm.escalation_level),
                alarm.assigned_oncall,
                payload_json,
            ],
        )?;
        Ok(())
    }

    /// Retrieves an [`ActiveAlarm`] by `alarm_id`.
    pub fn get_alarm(&self, alarm_id: &str) -> Result<Option<ActiveAlarm>, TelemetryError> {
        let conn = self.lock_conn()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM alarms WHERE alarm_id = ?1",
                params![alarm_id.trim()],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(json) => Ok(Some(serde_json::from_str(&json)?)),
            None => Ok(None),
        }
    }

    /// Finds an existing open (`Firing` or `Acknowledged`) alarm for `rule_id`.
    pub fn get_open_alarm_for_rule(
        &self,
        rule_id: &str,
    ) -> Result<Option<ActiveAlarm>, TelemetryError> {
        let conn = self.lock_conn()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM alarms
                 WHERE rule_id = ?1 AND state IN ('firing', 'acknowledged')
                 ORDER BY triggered_epoch_s DESC, rowid DESC
                 LIMIT 1",
                params![rule_id.trim()],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(json) => Ok(Some(serde_json::from_str(&json)?)),
            None => Ok(None),
        }
    }

    /// Lists persisted alarms filtered optionally by [`AlarmState`] (newest first).
    pub fn list_alarms(
        &self,
        state_filter: Option<AlarmState>,
    ) -> Result<Vec<ActiveAlarm>, TelemetryError> {
        let conn = self.lock_conn()?;
        let mut out = Vec::new();
        if let Some(st) = state_filter {
            let mut stmt = conn.prepare(
                "SELECT payload_json FROM alarms
                 WHERE state = ?1
                 ORDER BY triggered_epoch_s DESC, rowid DESC",
            )?;
            let rows = stmt.query_map(params![st.as_str()], |row| row.get::<_, String>(0))?;
            for row in rows {
                out.push(serde_json::from_str(&row?)?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT payload_json FROM alarms
                 ORDER BY triggered_epoch_s DESC, rowid DESC",
            )?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            for row in rows {
                out.push(serde_json::from_str(&row?)?);
            }
        }
        Ok(out)
    }

    /// Lists all open (`Firing` or `Acknowledged`) alarms.
    pub fn list_active_alarms(&self) -> Result<Vec<ActiveAlarm>, TelemetryError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT payload_json FROM alarms
             WHERE state IN ('firing', 'acknowledged')
             ORDER BY triggered_epoch_s DESC, rowid DESC",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(serde_json::from_str(&row?)?);
        }
        Ok(out)
    }
}

/// Stateful SLO evaluation, acknowledgement, and on-call escalation engine.
pub struct AlarmEngine {
    store: Arc<AlarmStore>,
    registered_rules: Mutex<Vec<SloAlertRule>>,
}

impl std::fmt::Debug for AlarmEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AlarmEngine").finish_non_exhaustive()
    }
}

impl AlarmEngine {
    /// Creates an [`AlarmEngine`] backed by `store`.
    pub fn new(store: Arc<AlarmStore>) -> Self {
        Self {
            store,
            registered_rules: Mutex::new(Vec::new()),
        }
    }

    /// Creates an [`AlarmEngine`] pre-populated with `rules` for automatic evaluation
    /// on incoming trace ingestion via [`crate::TelemetryGatewayServer`].
    pub fn with_rules(store: Arc<AlarmStore>, rules: Vec<SloAlertRule>) -> Self {
        Self {
            store,
            registered_rules: Mutex::new(rules),
        }
    }

    /// Borrows the underlying [`AlarmStore`].
    pub fn store(&self) -> &Arc<AlarmStore> {
        &self.store
    }

    /// Replaces the rule set automatically evaluated when attached to a gateway server.
    pub fn set_rules(&self, rules: Vec<SloAlertRule>) -> Result<(), TelemetryError> {
        let mut guard = self
            .registered_rules
            .lock()
            .map_err(|e| TelemetryError::LockPoisoned(e.to_string()))?;
        *guard = rules;
        Ok(())
    }

    /// Returns a snapshot of the registered [`SloAlertRule`]s.
    pub fn rules(&self) -> Result<Vec<SloAlertRule>, TelemetryError> {
        let guard = self
            .registered_rules
            .lock()
            .map_err(|e| TelemetryError::LockPoisoned(e.to_string()))?;
        Ok(guard.clone())
    }

    /// Registers or updates an [`OncallSchedule`] in the backing [`AlarmStore`].
    pub fn upsert_schedule(&self, schedule: &OncallSchedule) -> Result<(), TelemetryError> {
        self.store.upsert_schedule(schedule)
    }

    /// Evaluates the engine's registered rules against `telemetry_store`.
    pub fn evaluate_registered_rules(
        &self,
        telemetry_store: &TelemetryStore,
    ) -> Result<Vec<ActiveAlarm>, TelemetryError> {
        let rules = self.rules()?;
        if rules.is_empty() {
            return self.store.list_active_alarms();
        }
        self.evaluate_service_rules(telemetry_store, &rules)
    }

    /// Evaluates `rules` against `telemetry_store`, raising or updating open [`ActiveAlarm`]s
    /// idempotently on breach (assigning primary on-call from `OncallSchedule`) and resolving
    /// open alarms once telemetry recovers within SLO thresholds.
    ///
    /// Returns all currently active (`Firing` or `Acknowledged`) alarms across `rules`.
    pub fn evaluate_service_rules(
        &self,
        telemetry_store: &TelemetryStore,
        rules: &[SloAlertRule],
    ) -> Result<Vec<ActiveAlarm>, TelemetryError> {
        let mut active_out = Vec::new();

        for rule in rules {
            let summary = telemetry_store.service_slo_summary(&rule.service, rule.window_limit)?;
            let has_samples = summary.total_spans >= rule.min_sample_count;
            let error_breached = summary.error_rate > rule.max_error_rate;
            let latency_breached = summary.p99_ms > rule.max_p99_ms;
            let is_breached = has_samples && (error_breached || latency_breached);

            let existing = self.store.get_open_alarm_for_rule(&rule.rule_id)?;

            if is_breached {
                let schedule = self.store.get_schedule_for_service(&rule.service)?;
                let title = build_alarm_title(rule, error_breached, latency_breached);
                let detail = build_alarm_summary(rule, &summary);

                let alarm = match existing {
                    Some(mut open_alarm) => {
                        open_alarm.severity = rule.severity;
                        open_alarm.title = title;
                        open_alarm.summary = detail;
                        open_alarm.error_rate = summary.error_rate;
                        open_alarm.p99_ms = summary.p99_ms;
                        open_alarm.failing_route = summary.top_failing_route.clone();
                        if open_alarm.assigned_oncall.is_none() {
                            open_alarm.assigned_oncall =
                                schedule.map(|s| s.primary_actor);
                        }
                        open_alarm
                    }
                    None => {
                        let triggered_at_utc = now_utc_rfc3339();
                        let seq = ALARM_SEQ.fetch_add(1, Ordering::Relaxed);
                        let digest = sha256_hex(
                            format!("{}:{}:{}", rule.rule_id, triggered_at_utc, seq).as_bytes(),
                        );
                        let alarm_id = format!("alm-{}", &digest[..12]);
                        ActiveAlarm {
                            alarm_id,
                            rule_id: rule.rule_id.clone(),
                            service: rule.service.clone(),
                            severity: rule.severity,
                            state: AlarmState::Firing,
                            title,
                            summary: detail,
                            error_rate: summary.error_rate,
                            p99_ms: summary.p99_ms,
                            failing_route: summary.top_failing_route.clone(),
                            triggered_at_utc,
                            acknowledged_by: None,
                            acknowledged_at_utc: None,
                            escalation_level: 0,
                            assigned_oncall: schedule.map(|s| s.primary_actor),
                        }
                    }
                };

                self.store.save_alarm(&alarm)?;
                active_out.push(alarm);
            } else if has_samples {
                if let Some(mut open_alarm) = existing {
                    open_alarm.state = AlarmState::Resolved;
                    open_alarm.error_rate = summary.error_rate;
                    open_alarm.p99_ms = summary.p99_ms;
                    open_alarm.failing_route = summary.top_failing_route.clone();
                    open_alarm.summary = format!(
                        "Recovered within SLO across {} spans (error_rate={:.2}%, p99={:.1}ms)",
                        summary.total_spans,
                        summary.error_rate * 100.0,
                        summary.p99_ms
                    );
                    self.store.save_alarm(&open_alarm)?;
                }
            } else if let Some(open_alarm) = existing {
                active_out.push(open_alarm);
            }
        }

        Ok(active_out)
    }

    /// Marks `alarm_id` as [`AlarmState::Acknowledged`] by `actor`.
    pub fn acknowledge_alarm(
        &self,
        alarm_id: &str,
        actor: &str,
    ) -> Result<ActiveAlarm, TelemetryError> {
        let trimmed_actor = actor.trim();
        if trimmed_actor.is_empty() {
            return Err(TelemetryError::InvalidInput(
                "acknowledging actor must not be empty".to_string(),
            ));
        }

        let mut alarm = self
            .store
            .get_alarm(alarm_id)?
            .ok_or_else(|| TelemetryError::NotFound(format!("alarm `{alarm_id}` not found")))?;

        alarm.state = AlarmState::Acknowledged;
        alarm.acknowledged_by = Some(trimmed_actor.to_string());
        alarm.acknowledged_at_utc = Some(now_utc_rfc3339());
        self.store.save_alarm(&alarm)?;
        Ok(alarm)
    }

    /// Manually transitions `alarm_id` to [`AlarmState::Resolved`].
    pub fn resolve_alarm(&self, alarm_id: &str) -> Result<ActiveAlarm, TelemetryError> {
        let mut alarm = self
            .store
            .get_alarm(alarm_id)?
            .ok_or_else(|| TelemetryError::NotFound(format!("alarm `{alarm_id}` not found")))?;
        alarm.state = AlarmState::Resolved;
        self.store.save_alarm(&alarm)?;
        Ok(alarm)
    }

    /// Checks all unacknowledged (`Firing`) alarms against `now_epoch_secs` and their
    /// service [`OncallSchedule`]. When `now_epoch_secs - triggered_epoch_secs >= escalate_after_secs`,
    /// increments `escalation_level` and reassigns `assigned_oncall` to `secondary_actor`.
    pub fn escalate_unacknowledged(
        &self,
        now_epoch_secs: i64,
    ) -> Result<Vec<ActiveAlarm>, TelemetryError> {
        let firing = self.store.list_alarms(Some(AlarmState::Firing))?;
        let mut escalated = Vec::new();

        for mut alarm in firing {
            let Some(schedule) = self.store.get_schedule_for_service(&alarm.service)? else {
                continue;
            };
            let triggered_epoch = parse_epoch_secs_lossy(&alarm.triggered_at_utc);
            let elapsed_i64 = now_epoch_secs - triggered_epoch;
            if elapsed_i64 < 0 {
                continue;
            }
            let elapsed_secs = elapsed_i64 as u64;
            if elapsed_secs < schedule.escalate_after_secs {
                continue;
            }

            let target_level = match elapsed_secs.checked_div(schedule.escalate_after_secs) {
                Some(steps) => u32::try_from(steps.max(1)).unwrap_or(u32::MAX),
                None => alarm.escalation_level.max(1),
            };

            if target_level > alarm.escalation_level
                || alarm.assigned_oncall.as_deref() != Some(schedule.secondary_actor.as_str())
            {
                alarm.escalation_level = target_level.max(alarm.escalation_level + 1).min(
                    if schedule.escalate_after_secs == 0 {
                        1
                    } else {
                        target_level
                    },
                );
                alarm.assigned_oncall = Some(schedule.secondary_actor.clone());
                self.store.save_alarm(&alarm)?;
                escalated.push(alarm);
            }
        }

        Ok(escalated)
    }
}

/// Renders a multi-line CLI warning banner when one or more alarms in `alarms` are in
/// [`AlarmState::Firing`] (`product-plan.md §2`: *"Shows a warning when an alarm is active"*).
/// Returns `None` when zero alarms are currently `Firing`.
pub fn format_cli_alarm_banner(alarms: &[ActiveAlarm]) -> Option<String> {
    let firing: Vec<&ActiveAlarm> = alarms
        .iter()
        .filter(|a| a.state == AlarmState::Firing)
        .collect();
    if firing.is_empty() {
        return None;
    }

    let mut lines = Vec::with_capacity(firing.len() + 3);
    lines.push(format!(
        "WARNING: {} active Makefast alarm(s) firing:",
        firing.len()
    ));
    for alarm in firing {
        let route_suffix = alarm
            .failing_route
            .as_deref()
            .map(|r| format!(", route={r}"))
            .unwrap_or_default();
        let oncall_suffix = alarm
            .assigned_oncall
            .as_deref()
            .map(|actor| format!(", oncall={actor} (L{})", alarm.escalation_level))
            .unwrap_or_default();
        lines.push(format!(
            "  - [{:?}] {} ({}): {} — error_rate={:.2}%, p99={:.1}ms{}{}",
            alarm.severity,
            alarm.service,
            alarm.alarm_id,
            alarm.title,
            alarm.error_rate * 100.0,
            alarm.p99_ms,
            route_suffix,
            oncall_suffix,
        ));
    }
    lines.push("Run `makefast incidents` or acknowledge active alarms to silence this warning.".to_string());

    Some(lines.join("\n"))
}

/// Bridges a firing [`ActiveAlarm`] directly into an [`mf_protocol::IncidentAlert`]
/// (`AlertSource::OpenTelemetry`) so `mf-incident` can immediately fork and reproduce.
pub fn alarm_to_incident_alert(alarm: &ActiveAlarm) -> IncidentAlert {
    let mut metadata = BTreeMap::new();
    metadata.insert("rule_id".to_string(), alarm.rule_id.clone());
    metadata.insert(
        "severity".to_string(),
        serde_json::to_string(&alarm.severity)
            .unwrap_or_default()
            .trim_matches('"')
            .to_string(),
    );
    metadata.insert("state".to_string(), alarm.state.as_str().to_string());
    metadata.insert("p99_ms".to_string(), format!("{:.2}", alarm.p99_ms));
    metadata.insert(
        "escalation_level".to_string(),
        alarm.escalation_level.to_string(),
    );
    if let Some(oncall) = &alarm.assigned_oncall {
        metadata.insert("assigned_oncall".to_string(), oncall.clone());
    }
    if let Some(ack_by) = &alarm.acknowledged_by {
        metadata.insert("acknowledged_by".to_string(), ack_by.clone());
    }

    let error_rate_pct = ((alarm.error_rate * 100.0) * 10_000.0).round() / 10_000.0;

    IncidentAlert {
        incident_id: alarm.alarm_id.clone(),
        source: AlertSource::OpenTelemetry,
        service: alarm.service.clone(),
        title: alarm.title.clone(),
        triggered_at_utc: alarm.triggered_at_utc.clone(),
        failing_route: alarm.failing_route.clone(),
        error_rate_pct: Some(error_rate_pct),
        metadata,
    }
}

fn build_alarm_title(rule: &SloAlertRule, error_breached: bool, latency_breached: bool) -> String {
    match (error_breached, latency_breached) {
        (true, true) => format!(
            "[SLO Breach] {} error rate and p99 latency exceeded budget",
            rule.service
        ),
        (true, false) => format!(
            "[SLO Breach] {} 5xx error rate exceeded {:.2}% budget",
            rule.service,
            rule.max_error_rate * 100.0
        ),
        (false, true) => format!(
            "[SLO Breach] {} p99 latency exceeded {:.1}ms budget",
            rule.service, rule.max_p99_ms
        ),
        (false, false) => format!("[SLO Breach] {} alert triggered", rule.service),
    }
}

fn build_alarm_summary(
    rule: &SloAlertRule,
    summary: &crate::store::ServiceSloSummary,
) -> String {
    let route_info = summary
        .top_failing_route
        .as_deref()
        .map(|r| format!("; top_failing_route={r}"))
        .unwrap_or_default();
    format!(
        "Observed error_rate={:.2}% (budget {:.2}%), p99={:.1}ms (budget {:.1}ms) across {} spans{}",
        summary.error_rate * 100.0,
        rule.max_error_rate * 100.0,
        summary.p99_ms,
        rule.max_p99_ms,
        summary.total_spans,
        route_info
    )
}

fn parse_epoch_secs_lossy(raw_rfc3339: &str) -> i64 {
    DateTime::parse_from_rfc3339(raw_rfc3339.trim())
        .map(|dt| dt.with_timezone(&Utc).timestamp())
        .unwrap_or_else(|_| Utc::now().timestamp())
}
