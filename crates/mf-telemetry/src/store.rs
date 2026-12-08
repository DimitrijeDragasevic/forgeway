//! ClickHouse-schema-compatible SQLite WAL store (`TelemetryStore`) for OTLP traces,
//! metrics, and logs, SLO percentile aggregation, and production ClickHouse DDL export
//! (`product-plan.md §3.8, §3.10`).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use chrono::{DateTime, Utc};
use mf_protocol::{
    now_utc_rfc3339, FeatureComparisonProfile, TelemetryConsoleSummary, TelemetryServiceOverview,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::TelemetryError;

fn default_now_utc() -> String {
    now_utc_rfc3339()
}

fn default_severity_info() -> String {
    "INFO".to_string()
}

fn deserialize_string_map<'de, D>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw: Option<BTreeMap<String, Value>> = Option::deserialize(deserializer)?;
    let mut out = BTreeMap::new();
    if let Some(map) = raw {
        for (k, v) in map {
            let val_str = match v {
                Value::String(s) => s,
                Value::Null => continue,
                other => other.to_string(),
            };
            out.insert(k, val_str);
        }
    }
    Ok(out)
}

/// Normalized OpenTelemetry span record stored in `otel_spans`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpanRecord {
    pub trace_id: String,
    pub span_id: String,
    pub service_name: String,
    pub operation_name: String,
    #[serde(default)]
    pub http_route: Option<String>,
    #[serde(default)]
    pub status_code: u16,
    pub duration_ms: f64,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default, deserialize_with = "deserialize_string_map")]
    pub attributes: BTreeMap<String, String>,
    #[serde(default = "default_now_utc")]
    pub recorded_at_utc: String,
}

/// Normalized OpenTelemetry / Prometheus metric data point stored in `otel_metrics`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricPoint {
    pub service_name: String,
    pub metric_name: String,
    #[serde(default, deserialize_with = "deserialize_string_map")]
    pub labels: BTreeMap<String, String>,
    pub value: f64,
    #[serde(default = "default_now_utc")]
    pub recorded_at_utc: String,
}

/// Type alias for [`MetricPoint`] for ergonomic batch ingestion callers.
pub type MetricRecord = MetricPoint;

/// Type alias for [`MetricPoint`] used across OTLP Protobuf and ClickHouse pipelines.
pub type MetricSample = MetricPoint;

/// Normalized OpenTelemetry log record stored in `otel_logs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogRecord {
    pub service_name: String,
    #[serde(default = "default_severity_info")]
    pub severity_text: String,
    pub body: String,
    #[serde(default)]
    pub trace_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_string_map")]
    pub attributes: BTreeMap<String, String>,
    #[serde(default = "default_now_utc")]
    pub recorded_at_utc: String,
}

/// Aggregated SLO availability and latency percentile summary over a span window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServiceSloSummary {
    pub service_name: String,
    pub total_spans: u64,
    pub error_spans: u64,
    pub error_rate: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub top_failing_route: Option<String>,
}

/// Counts of telemetry records deleted by [`TelemetryStore::prune_before_epoch_ms`] or
/// [`TelemetryStore::prune_older_than`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryPruneSummary {
    pub spans_deleted: usize,
    pub metrics_deleted: usize,
    pub logs_deleted: usize,
}

/// Thread-safe SQLite WAL telemetry store mirroring the production ClickHouse schema.
pub struct TelemetryStore {
    conn: Mutex<Connection>,
}

impl std::fmt::Debug for TelemetryStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelemetryStore").finish_non_exhaustive()
    }
}

impl TelemetryStore {
    /// Opens (or creates) a persistent SQLite WAL telemetry store at `path`.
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

    /// Opens an ephemeral in-memory SQLite store initialized with the OTel tables.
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

             CREATE TABLE IF NOT EXISTS otel_spans (
                 trace_id          TEXT NOT NULL,
                 span_id           TEXT NOT NULL,
                 service_name      TEXT NOT NULL,
                 operation_name    TEXT NOT NULL,
                 http_route        TEXT,
                 status_code       INTEGER NOT NULL,
                 duration_ms       REAL NOT NULL,
                 is_error          INTEGER NOT NULL,
                 attributes_json   TEXT NOT NULL,
                 recorded_at_utc   TEXT NOT NULL,
                 recorded_epoch_ms INTEGER NOT NULL,
                 PRIMARY KEY (trace_id, span_id)
             );

             CREATE INDEX IF NOT EXISTS idx_otel_spans_service_time
                 ON otel_spans(service_name, recorded_epoch_ms DESC);

             CREATE TABLE IF NOT EXISTS otel_metrics (
                 id                INTEGER PRIMARY KEY AUTOINCREMENT,
                 service_name      TEXT NOT NULL,
                 metric_name       TEXT NOT NULL,
                 labels_json       TEXT NOT NULL,
                 value             REAL NOT NULL,
                 recorded_at_utc   TEXT NOT NULL,
                 recorded_epoch_ms INTEGER NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_otel_metrics_service_metric_time
                 ON otel_metrics(service_name, metric_name, recorded_epoch_ms DESC);

             CREATE TABLE IF NOT EXISTS otel_logs (
                 id                INTEGER PRIMARY KEY AUTOINCREMENT,
                 service_name      TEXT NOT NULL,
                 severity_text     TEXT NOT NULL,
                 body              TEXT NOT NULL,
                 trace_id          TEXT,
                 attributes_json   TEXT NOT NULL,
                 recorded_at_utc   TEXT NOT NULL,
                 recorded_epoch_ms INTEGER NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_otel_logs_service_time
                 ON otel_logs(service_name, recorded_epoch_ms DESC);

             CREATE TABLE IF NOT EXISTS feature_profiles (
                 profile_id        TEXT PRIMARY KEY,
                 app_name          TEXT NOT NULL,
                 feature_name      TEXT NOT NULL,
                 verdict           TEXT NOT NULL,
                 profile_json      TEXT NOT NULL,
                 created_at_utc    TEXT NOT NULL,
                 recorded_epoch_ms INTEGER NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_feature_profiles_time
                 ON feature_profiles(recorded_epoch_ms DESC);",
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

    /// Exports the production ClickHouse `MergeTree` DDL SQL matching `otel_spans`,
    /// `otel_metrics`, and `otel_logs`.
    pub fn render_clickhouse_schema_sql() -> String {
        render_clickhouse_schema_sql()
    }

    /// Deletes spans, metrics, and logs whose `recorded_epoch_ms < cutoff_epoch_ms`
    /// in a single transaction, returning the number of rows deleted per table.
    pub fn prune_before_epoch_ms(
        &self,
        cutoff_epoch_ms: i64,
    ) -> Result<TelemetryPruneSummary, TelemetryError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let spans_deleted = tx.execute(
            "DELETE FROM otel_spans WHERE recorded_epoch_ms < ?1",
            params![cutoff_epoch_ms],
        )?;
        let metrics_deleted = tx.execute(
            "DELETE FROM otel_metrics WHERE recorded_epoch_ms < ?1",
            params![cutoff_epoch_ms],
        )?;
        let logs_deleted = tx.execute(
            "DELETE FROM otel_logs WHERE recorded_epoch_ms < ?1",
            params![cutoff_epoch_ms],
        )?;
        tx.commit()?;
        Ok(TelemetryPruneSummary {
            spans_deleted,
            metrics_deleted,
            logs_deleted,
        })
    }

    /// Deletes spans, metrics, and logs older than `retention` relative to current UTC time.
    pub fn prune_older_than(
        &self,
        retention: Duration,
    ) -> Result<TelemetryPruneSummary, TelemetryError> {
        let retention_ms = i64::try_from(retention.as_millis()).unwrap_or(i64::MAX);
        let cutoff_ms = Utc::now().timestamp_millis().saturating_sub(retention_ms);
        self.prune_before_epoch_ms(cutoff_ms)
    }

    /// Executes `PRAGMA wal_checkpoint(TRUNCATE)` to bound WAL file growth on disk,
    /// returning `(busy, log_frames, checkpointed_frames)`.
    pub fn wal_checkpoint_truncate(&self) -> Result<(i64, i64, i64), TelemetryError> {
        let conn = self.lock_conn()?;
        let triple = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE);", [], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?;
        Ok(triple)
    }

    /// Prunes telemetry records older than `retention` and immediately runs
    /// `PRAGMA wal_checkpoint(TRUNCATE)` to reclaim WAL disk space.
    pub fn prune_and_checkpoint(
        &self,
        retention: Duration,
    ) -> Result<TelemetryPruneSummary, TelemetryError> {
        let summary = self.prune_older_than(retention)?;
        let _ = self.wal_checkpoint_truncate()?;
        Ok(summary)
    }

    /// Inserts a batch of [`SpanRecord`] items inside a single SQLite transaction.
    pub fn insert_spans(&self, spans: &[SpanRecord]) -> Result<usize, TelemetryError> {
        if spans.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let mut inserted = 0usize;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO otel_spans (
                     trace_id,
                     span_id,
                     service_name,
                     operation_name,
                     http_route,
                     status_code,
                     duration_ms,
                     is_error,
                     attributes_json,
                     recorded_at_utc,
                     recorded_epoch_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(trace_id, span_id) DO UPDATE SET
                     service_name      = excluded.service_name,
                     operation_name    = excluded.operation_name,
                     http_route        = excluded.http_route,
                     status_code       = excluded.status_code,
                     duration_ms       = excluded.duration_ms,
                     is_error          = excluded.is_error,
                     attributes_json   = excluded.attributes_json,
                     recorded_at_utc   = excluded.recorded_at_utc,
                     recorded_epoch_ms = excluded.recorded_epoch_ms",
            )?;

            for span in spans {
                let trace_id = span.trace_id.trim();
                let span_id = span.span_id.trim();
                let service_name = span.service_name.trim();
                if trace_id.is_empty() || span_id.is_empty() || service_name.is_empty() {
                    return Err(TelemetryError::InvalidInput(
                        "span trace_id, span_id, and service_name must not be empty".to_string(),
                    ));
                }
                let duration_ms = if span.duration_ms.is_finite() && span.duration_ms >= 0.0 {
                    span.duration_ms
                } else {
                    0.0
                };
                let is_error = span.is_error || span.status_code >= 500;
                let http_route = span
                    .http_route
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let recorded_at = normalized_timestamp_or_now(&span.recorded_at_utc);
                let epoch_ms = parse_epoch_ms_lossy(&recorded_at);
                let attributes_json = serde_json::to_string(&span.attributes)?;

                stmt.execute(params![
                    trace_id,
                    span_id,
                    service_name,
                    span.operation_name.trim(),
                    http_route,
                    i64::from(span.status_code),
                    duration_ms,
                    i64::from(is_error),
                    attributes_json,
                    recorded_at,
                    epoch_ms,
                ])?;
                inserted += 1;
            }
        }
        tx.commit()?;
        Ok(inserted)
    }

    /// Inserts a batch of [`MetricPoint`] items inside a single SQLite transaction.
    /// Non-finite float samples (`NaN`, `+Inf`, `-Inf`) are safely skipped so SQLite `NOT NULL`
    /// and downstream JSON consumers remain valid.
    pub fn insert_metrics(&self, metrics: &[MetricPoint]) -> Result<usize, TelemetryError> {
        if metrics.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let mut inserted = 0usize;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO otel_metrics (
                     service_name,
                     metric_name,
                     labels_json,
                     value,
                     recorded_at_utc,
                     recorded_epoch_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;

            for point in metrics {
                if !point.value.is_finite() {
                    continue;
                }
                let service_name = point.service_name.trim();
                let metric_name = point.metric_name.trim();
                if service_name.is_empty() || metric_name.is_empty() {
                    return Err(TelemetryError::InvalidInput(
                        "metric service_name and metric_name must not be empty".to_string(),
                    ));
                }
                let recorded_at = normalized_timestamp_or_now(&point.recorded_at_utc);
                let epoch_ms = parse_epoch_ms_lossy(&recorded_at);
                let labels_json = serde_json::to_string(&point.labels)?;

                stmt.execute(params![
                    service_name,
                    metric_name,
                    labels_json,
                    point.value,
                    recorded_at,
                    epoch_ms,
                ])?;
                inserted += 1;
            }
        }
        tx.commit()?;
        Ok(inserted)
    }

    /// Inserts a batch of [`LogRecord`] items inside a single SQLite transaction.
    pub fn insert_logs(&self, logs: &[LogRecord]) -> Result<usize, TelemetryError> {
        if logs.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let mut inserted = 0usize;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO otel_logs (
                     service_name,
                     severity_text,
                     body,
                     trace_id,
                     attributes_json,
                     recorded_at_utc,
                     recorded_epoch_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;

            for log in logs {
                let service_name = log.service_name.trim();
                if service_name.is_empty() {
                    return Err(TelemetryError::InvalidInput(
                        "log service_name must not be empty".to_string(),
                    ));
                }
                let severity = {
                    let trimmed = log.severity_text.trim();
                    if trimmed.is_empty() {
                        "INFO"
                    } else {
                        trimmed
                    }
                };
                let trace_id = log
                    .trace_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let recorded_at = normalized_timestamp_or_now(&log.recorded_at_utc);
                let epoch_ms = parse_epoch_ms_lossy(&recorded_at);
                let attributes_json = serde_json::to_string(&log.attributes)?;

                stmt.execute(params![
                    service_name,
                    severity,
                    log.body,
                    trace_id,
                    attributes_json,
                    recorded_at,
                    epoch_ms,
                ])?;
                inserted += 1;
            }
        }
        tx.commit()?;
        Ok(inserted)
    }

    /// Lists up to `limit` most recent spans for `service_name` (newest first).
    pub fn list_spans(
        &self,
        service_name: &str,
        limit: usize,
    ) -> Result<Vec<SpanRecord>, TelemetryError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let sql_limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT trace_id, span_id, service_name, operation_name, http_route,
                    status_code, duration_ms, is_error, attributes_json, recorded_at_utc
             FROM otel_spans
             WHERE service_name = ?1
             ORDER BY recorded_epoch_ms DESC, rowid DESC
             LIMIT ?2",
        )?;

        let rows = stmt.query_map(params![service_name.trim(), sql_limit], |row| {
            let status_i64: i64 = row.get(5)?;
            let is_err_i64: i64 = row.get(7)?;
            let attrs_raw: String = row.get(8)?;
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                u16::try_from(status_i64).unwrap_or(0),
                row.get::<_, f64>(6)?,
                is_err_i64 != 0,
                attrs_raw,
                row.get::<_, String>(9)?,
            ))
        })?;

        let mut out = Vec::new();
        for row in rows {
            let (
                trace_id,
                span_id,
                svc,
                operation_name,
                http_route,
                status_code,
                duration_ms,
                is_error,
                attrs_raw,
                recorded_at_utc,
            ) = row?;
            let attributes: BTreeMap<String, String> = serde_json::from_str(&attrs_raw)?;
            out.push(SpanRecord {
                trace_id,
                span_id,
                service_name: svc,
                operation_name,
                http_route,
                status_code,
                duration_ms,
                is_error,
                attributes,
                recorded_at_utc,
            });
        }
        Ok(out)
    }

    /// Lists up to `limit` most recent log records for `service_name` (newest first).
    pub fn list_logs(
        &self,
        service_name: &str,
        limit: usize,
    ) -> Result<Vec<LogRecord>, TelemetryError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let sql_limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT service_name, severity_text, body, trace_id, attributes_json, recorded_at_utc
             FROM otel_logs
             WHERE service_name = ?1
             ORDER BY recorded_epoch_ms DESC, id DESC
             LIMIT ?2",
        )?;

        let rows = stmt.query_map(params![service_name.trim(), sql_limit], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
            ))
        })?;

        let mut out = Vec::new();
        for row in rows {
            let (svc, severity_text, body, trace_id, attrs_raw, recorded_at_utc) = row?;
            let attributes: BTreeMap<String, String> = serde_json::from_str(&attrs_raw)?;
            out.push(LogRecord {
                service_name: svc,
                severity_text,
                body,
                trace_id,
                attributes,
                recorded_at_utc,
            });
        }
        Ok(out)
    }

    /// Returns all distinct `service_name` values observed across spans, metrics, and logs.
    pub fn discovered_services(&self) -> Result<Vec<String>, TelemetryError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT DISTINCT service_name FROM (
                 SELECT service_name FROM otel_spans
                 UNION
                 SELECT service_name FROM otel_metrics
                 UNION
                 SELECT service_name FROM otel_logs
             ) ORDER BY service_name ASC",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut services = Vec::new();
        for row in rows {
            services.push(row?);
        }
        Ok(services)
    }

    /// Computes SLO summary metrics (`total_spans`, `error_spans`, `error_rate`,
    /// `p50_ms`, `p95_ms`, `p99_ms`, and `top_failing_route`) over the most recent
    /// `window_limit` spans for `service_name`.
    pub fn service_slo_summary(
        &self,
        service_name: &str,
        window_limit: usize,
    ) -> Result<ServiceSloSummary, TelemetryError> {
        let trimmed_service = service_name.trim();
        let spans = self.list_spans(trimmed_service, window_limit)?;
        if spans.is_empty() {
            return Ok(ServiceSloSummary {
                service_name: trimmed_service.to_string(),
                total_spans: 0,
                error_spans: 0,
                error_rate: 0.0,
                p50_ms: 0.0,
                p95_ms: 0.0,
                p99_ms: 0.0,
                top_failing_route: None,
            });
        }

        let total_spans = spans.len() as u64;
        let mut error_spans = 0u64;
        let mut durations = Vec::with_capacity(spans.len());
        let mut failing_routes: BTreeMap<String, u64> = BTreeMap::new();

        for span in &spans {
            if span.duration_ms.is_finite() {
                durations.push(span.duration_ms.max(0.0));
            }
            if span.is_error || span.status_code >= 500 {
                error_spans += 1;
                if let Some(route) = span
                    .http_route
                    .as_deref()
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                {
                    *failing_routes.entry(route.to_string()).or_insert(0) += 1;
                } else if span.operation_name.starts_with('/') {
                    *failing_routes
                        .entry(span.operation_name.clone())
                        .or_insert(0) += 1;
                }
            }
        }

        durations.sort_by(|a, b| a.total_cmp(b));

        let error_rate = ((error_spans as f64) / (total_spans as f64)).clamp(0.0, 1.0);
        let p50_ms = nearest_rank_percentile(&durations, 0.50);
        let p95_ms = nearest_rank_percentile(&durations, 0.95);
        let p99_ms = nearest_rank_percentile(&durations, 0.99);

        let top_failing_route = failing_routes
            .into_iter()
            .max_by(|(route_a, count_a), (route_b, count_b)| {
                count_a.cmp(count_b).then_with(|| route_b.cmp(route_a))
            })
            .map(|(route, _)| route);

        Ok(ServiceSloSummary {
            service_name: trimmed_service.to_string(),
            total_spans,
            error_spans,
            error_rate,
            p50_ms,
            p95_ms,
            p99_ms,
            top_failing_route,
        })
    }

    /// Queries up to `limit` most recent metric data points for `(service_name, metric_name)`,
    /// returned in chronological order (oldest-to-newest within the window).
    pub fn metric_series(
        &self,
        service_name: &str,
        metric_name: &str,
        limit: usize,
    ) -> Result<Vec<MetricPoint>, TelemetryError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let sql_limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT service_name, metric_name, labels_json, value, recorded_at_utc
             FROM otel_metrics
             WHERE service_name = ?1 AND metric_name = ?2
             ORDER BY recorded_epoch_ms DESC, id DESC
             LIMIT ?3",
        )?;

        let rows = stmt.query_map(
            params![service_name.trim(), metric_name.trim(), sql_limit],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, f64>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )?;

        let mut points = Vec::new();
        for row in rows {
            let (svc, metric, labels_raw, value, recorded_at_utc) = row?;
            let labels: BTreeMap<String, String> = serde_json::from_str(&labels_raw)?;
            points.push(MetricPoint {
                service_name: svc,
                metric_name: metric,
                labels,
                value,
                recorded_at_utc,
            });
        }
        points.reverse();
        Ok(points)
    }

    /// Returns all stored metric samples in chronological order along with their epoch millisecond
    /// timestamps (`(MetricPoint, recorded_epoch_ms)`), used by the PromQL engine.
    pub fn all_metrics_with_epoch(&self) -> Result<Vec<(MetricPoint, i64)>, TelemetryError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT service_name, metric_name, labels_json, value, recorded_at_utc, recorded_epoch_ms
             FROM otel_metrics
             ORDER BY recorded_epoch_ms ASC, id ASC",
        )?;

        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, f64>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })?;

        let mut out = Vec::new();
        for row in rows {
            let (service_name, metric_name, labels_raw, value, recorded_at_utc, epoch_ms) = row?;
            let labels: BTreeMap<String, String> = serde_json::from_str(&labels_raw)?;
            out.push((
                MetricPoint {
                    service_name,
                    metric_name,
                    labels,
                    value,
                    recorded_at_utc,
                },
                epoch_ms,
            ));
        }
        Ok(out)
    }

    /// Returns all stored spans in chronological order along with their epoch millisecond
    /// timestamps (`(SpanRecord, recorded_epoch_ms)`), used to synthesize PromQL RED series.
    pub fn all_spans_with_epoch(&self) -> Result<Vec<(SpanRecord, i64)>, TelemetryError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT trace_id, span_id, service_name, operation_name, http_route,
                    status_code, duration_ms, is_error, attributes_json, recorded_at_utc, recorded_epoch_ms
             FROM otel_spans
             ORDER BY recorded_epoch_ms ASC, rowid ASC",
        )?;

        let rows = stmt.query_map([], |row| {
            let status_i64: i64 = row.get(5)?;
            let is_err_i64: i64 = row.get(7)?;
            let attrs_raw: String = row.get(8)?;
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                u16::try_from(status_i64).unwrap_or(0),
                row.get::<_, f64>(6)?,
                is_err_i64 != 0,
                attrs_raw,
                row.get::<_, String>(9)?,
                row.get::<_, i64>(10)?,
            ))
        })?;

        let mut out = Vec::new();
        for row in rows {
            let (
                trace_id,
                span_id,
                service_name,
                operation_name,
                http_route,
                status_code,
                duration_ms,
                is_error,
                attrs_raw,
                recorded_at_utc,
                epoch_ms,
            ) = row?;
            let attributes: BTreeMap<String, String> = serde_json::from_str(&attrs_raw)?;
            out.push((
                SpanRecord {
                    trace_id,
                    span_id,
                    service_name,
                    operation_name,
                    http_route,
                    status_code,
                    duration_ms,
                    is_error,
                    attributes,
                    recorded_at_utc,
                },
                epoch_ms,
            ));
        }
        Ok(out)
    }

    /// Persists (or updates) a [`FeatureComparisonProfile`] in the `feature_profiles` SQLite table.
    pub fn save_feature_profile(
        &self,
        profile: &FeatureComparisonProfile,
    ) -> Result<(), TelemetryError> {
        let profile_id = profile.profile_id.trim();
        if profile_id.is_empty() {
            return Err(TelemetryError::InvalidInput(
                "feature profile_id must not be empty".to_string(),
            ));
        }
        let created_at = normalized_timestamp_or_now(&profile.created_at_utc);
        let epoch_ms = parse_epoch_ms_lossy(&created_at);
        let profile_json = serde_json::to_string(profile)?;
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO feature_profiles (
                 profile_id,
                 app_name,
                 feature_name,
                 verdict,
                 profile_json,
                 created_at_utc,
                 recorded_epoch_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(profile_id) DO UPDATE SET
                 app_name          = excluded.app_name,
                 feature_name      = excluded.feature_name,
                 verdict           = excluded.verdict,
                 profile_json      = excluded.profile_json,
                 created_at_utc    = excluded.created_at_utc,
                 recorded_epoch_ms = excluded.recorded_epoch_ms",
            params![
                profile_id,
                profile.app_name.trim(),
                profile.feature_name.trim(),
                profile.delta.verdict.trim(),
                profile_json,
                created_at,
                epoch_ms,
            ],
        )?;
        Ok(())
    }

    /// Lists up to `limit` most recently recorded [`FeatureComparisonProfile`] entries (newest first).
    pub fn list_feature_profiles(
        &self,
        limit: usize,
    ) -> Result<Vec<FeatureComparisonProfile>, TelemetryError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let sql_limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT profile_json
             FROM feature_profiles
             ORDER BY recorded_epoch_ms DESC, rowid DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![sql_limit], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            let raw = row?;
            let parsed: FeatureComparisonProfile = serde_json::from_str(&raw)?;
            out.push(parsed);
        }
        Ok(out)
    }

    /// Returns aggregate OTLP span/metric/log counts and per-service SLO summaries
    /// for the Makefast Web Console (`/api/extended-snapshot` & `/api/v1/telemetry/summary`).
    pub fn console_summary(&self) -> Result<TelemetryConsoleSummary, TelemetryError> {
        let (total_spans, total_metrics, total_logs) = {
            let conn = self.lock_conn()?;
            let spans: i64 =
                conn.query_row("SELECT COUNT(*) FROM otel_spans", [], |row| row.get(0))?;
            let metrics: i64 =
                conn.query_row("SELECT COUNT(*) FROM otel_metrics", [], |row| row.get(0))?;
            let logs: i64 =
                conn.query_row("SELECT COUNT(*) FROM otel_logs", [], |row| row.get(0))?;
            (
                u64::try_from(spans).unwrap_or(0),
                u64::try_from(metrics).unwrap_or(0),
                u64::try_from(logs).unwrap_or(0),
            )
        };

        let discovered = self.discovered_services()?;
        let mut services = Vec::with_capacity(discovered.len());
        for svc in discovered {
            let slo = self.service_slo_summary(&svc, 1_000)?;
            services.push(TelemetryServiceOverview {
                service: slo.service_name,
                total_spans: slo.total_spans,
                error_spans: slo.error_spans,
                error_rate: slo.error_rate,
                p50_ms: slo.p50_ms,
                p95_ms: slo.p95_ms,
                p99_ms: slo.p99_ms,
                top_failing_route: slo.top_failing_route,
            });
        }

        Ok(TelemetryConsoleSummary {
            total_spans,
            total_metrics,
            total_logs,
            services,
        })
    }

    /// Retrieves a single persisted [`FeatureComparisonProfile`] by `profile_id`.
    pub fn get_feature_profile(
        &self,
        profile_id: &str,
    ) -> Result<Option<FeatureComparisonProfile>, TelemetryError> {
        let conn = self.lock_conn()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT profile_json FROM feature_profiles WHERE profile_id = ?1",
                params![profile_id.trim()],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(json_str) => Ok(Some(serde_json::from_str(&json_str)?)),
            None => Ok(None),
        }
    }
}

/// Emits the production ClickHouse `MergeTree` schema DDL SQL (`otel_spans`, `otel_metrics`,
/// `otel_logs`) matching `product-plan.md §3.10`.
pub fn render_clickhouse_schema_sql() -> String {
    r#"-- Makefast Unified OpenTelemetry ClickHouse Schema (`product-plan.md §3.10`)
CREATE TABLE IF NOT EXISTS otel_spans (
    trace_id        String,
    span_id         String,
    service_name    LowCardinality(String),
    operation_name  String,
    http_route      Nullable(String),
    status_code     UInt16,
    duration_ms     Float64,
    is_error        UInt8,
    attributes_json String,
    recorded_at_utc DateTime64(3, 'UTC')
)
ENGINE = MergeTree
PARTITION BY toYYYYMMDD(recorded_at_utc)
ORDER BY (service_name, recorded_at_utc, trace_id, span_id)
TTL toDateTime(recorded_at_utc) + INTERVAL 30 DAY;

CREATE TABLE IF NOT EXISTS otel_metrics (
    service_name    LowCardinality(String),
    metric_name     LowCardinality(String),
    labels_json     String,
    value           Float64,
    recorded_at_utc DateTime64(3, 'UTC')
)
ENGINE = MergeTree
PARTITION BY toYYYYMMDD(recorded_at_utc)
ORDER BY (service_name, metric_name, recorded_at_utc)
TTL toDateTime(recorded_at_utc) + INTERVAL 90 DAY;

CREATE TABLE IF NOT EXISTS otel_logs (
    service_name    LowCardinality(String),
    severity_text   LowCardinality(String),
    body            String,
    trace_id        Nullable(String),
    attributes_json String,
    recorded_at_utc DateTime64(3, 'UTC')
)
ENGINE = MergeTree
PARTITION BY toYYYYMMDD(recorded_at_utc)
ORDER BY (service_name, recorded_at_utc)
TTL toDateTime(recorded_at_utc) + INTERVAL 30 DAY;
"#
    .to_string()
}

fn nearest_rank_percentile(sorted_values: &[f64], quantile: f64) -> f64 {
    if sorted_values.is_empty() {
        return 0.0;
    }
    let q = quantile.clamp(0.0, 1.0);
    let rank = (q * (sorted_values.len() as f64)).ceil() as usize;
    let idx = rank.saturating_sub(1).min(sorted_values.len() - 1);
    sorted_values[idx]
}

fn normalized_timestamp_or_now(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        now_utc_rfc3339()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn parse_epoch_ms_lossy(raw_rfc3339: &str) -> i64 {
    DateTime::parse_from_rfc3339(raw_rfc3339.trim())
        .map(|dt| dt.with_timezone(&Utc).timestamp_millis())
        .unwrap_or_else(|_| Utc::now().timestamp_millis())
}
