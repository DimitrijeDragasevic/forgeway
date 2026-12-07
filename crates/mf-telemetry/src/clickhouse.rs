//! Async ClickHouse HTTP/TLS client (`ClickHouseClient` & `ClickHouseConfig`) backed by
//! `reqwest` + `rustls`, executing DDL schema bootstrapping, `JSONEachRow` batch ingestion,
//! and `quantileTDigest` SLO percentile queries (`product-plan.md §3.8, §3.10`).

use std::net::IpAddr;
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::{Certificate, Url};
use serde::Serialize;
use serde_json::Value;

use crate::store::{
    render_clickhouse_schema_sql, LogRecord, MetricSample, ServiceSloSummary, SpanRecord,
};
use crate::TelemetryError;

const DEFAULT_CLICKHOUSE_TIMEOUT: Duration = Duration::from_secs(15);
/// Maximum number of error response bytes read from ClickHouse HTTP error replies (64 KiB).
pub const MAX_CLICKHOUSE_ERROR_BODY_BYTES: usize = 64 * 1024;
/// Maximum number of response bytes read from ClickHouse HTTP success replies (16 MiB).
const MAX_CLICKHOUSE_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

/// Connection, TLS trust root, and authentication settings for [`ClickHouseClient`].
#[derive(Clone)]
pub struct ClickHouseConfig {
    pub endpoint: String,
    pub database: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub root_certificate_pem: Option<Vec<u8>>,
    pub timeout: Duration,
    /// When `true`, batch insert requests append `async_insert=1&wait_for_async_insert=1`.
    pub async_insert: bool,
}

impl std::fmt::Debug for ClickHouseConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClickHouseConfig")
            .field("endpoint", &self.endpoint)
            .field("database", &self.database)
            .field("username", &self.username)
            .field("has_password", &self.password.is_some())
            .field(
                "has_root_certificate_pem",
                &self.root_certificate_pem.is_some(),
            )
            .field("timeout", &self.timeout)
            .field("async_insert", &self.async_insert)
            .finish()
    }
}

impl ClickHouseConfig {
    /// Creates a [`ClickHouseConfig`] targeting `endpoint` (e.g. `https://localhost:8443`) and `database`.
    pub fn new(endpoint: impl Into<String>, database: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            database: database.into(),
            username: None,
            password: None,
            root_certificate_pem: None,
            timeout: DEFAULT_CLICKHOUSE_TIMEOUT,
            async_insert: false,
        }
    }

    /// Configures a custom PEM-encoded root CA / server certificate for `rustls` TLS verification.
    pub fn with_root_certificate_pem(mut self, pem: &[u8]) -> Self {
        self.root_certificate_pem = Some(pem.to_vec());
        self
    }

    /// Configures ClickHouse HTTP `username` and `password` credentials.
    pub fn with_auth(mut self, username: impl Into<String>, password: impl Into<String>) -> Self {
        self.username = Some(username.into());
        self.password = Some(password.into());
        self
    }

    /// Configures the ClickHouse HTTP `username`.
    pub fn with_username(mut self, username: impl Into<String>) -> Self {
        self.username = Some(username.into());
        self
    }

    /// Configures the ClickHouse HTTP `password`.
    pub fn with_password(mut self, password: impl Into<String>) -> Self {
        self.password = Some(password.into());
        self
    }

    /// Overrides the per-request HTTP timeout (default: 15s).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Enables or disables ClickHouse `async_insert=1` for `insert_*` batch calls.
    pub fn with_async_insert(mut self, enabled: bool) -> Self {
        self.async_insert = enabled;
        self
    }
}

/// Async ClickHouse HTTP client (`rustls-tls`) for schema creation, `JSONEachRow` batch inserts,
/// and `quantileTDigest` SLO aggregation queries.
#[derive(Clone)]
pub struct ClickHouseClient {
    http: reqwest::Client,
    endpoint: String,
    database: String,
    username: Option<String>,
    password: Option<String>,
    async_insert: bool,
}

impl std::fmt::Debug for ClickHouseClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClickHouseClient")
            .field("endpoint", &self.endpoint)
            .field("database", &self.database)
            .field("username", &self.username)
            .field("async_insert", &self.async_insert)
            .finish_non_exhaustive()
    }
}

#[derive(Serialize)]
struct ClickHouseSpanRow<'a> {
    trace_id: &'a str,
    span_id: &'a str,
    service_name: &'a str,
    operation_name: &'a str,
    http_route: Option<&'a str>,
    status_code: u16,
    duration_ms: f64,
    is_error: u8,
    attributes_json: String,
    recorded_at_utc: String,
}

#[derive(Serialize)]
struct ClickHouseMetricRow<'a> {
    service_name: &'a str,
    metric_name: &'a str,
    labels_json: String,
    value: f64,
    recorded_at_utc: String,
}

#[derive(Serialize)]
struct ClickHouseLogRow<'a> {
    service_name: &'a str,
    severity_text: &'a str,
    body: &'a str,
    trace_id: Option<&'a str>,
    attributes_json: String,
    recorded_at_utc: String,
}

impl ClickHouseClient {
    /// Builds a [`ClickHouseClient`] from `config`, initializing the `ring`-backed `rustls` TLS
    /// client and optional custom root CA certificate.
    pub fn new(config: ClickHouseConfig) -> Result<Self, TelemetryError> {
        let endpoint = validate_clickhouse_endpoint(&config.endpoint)?;
        let database = validate_clickhouse_identifier(config.database.trim())?;

        // Ensure ring CryptoProvider is installed for rustls 0.23 before building reqwest Client.
        let _ = rustls::crypto::ring::default_provider().install_default();

        let mut builder = reqwest::Client::builder()
            .use_rustls_tls()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(config.timeout);

        if let Some(ref pem) = config.root_certificate_pem {
            let cert = Certificate::from_pem(pem).map_err(|e| {
                TelemetryError::InvalidInput(format!(
                    "invalid ClickHouse root_certificate_pem: {e}"
                ))
            })?;
            builder = builder.add_root_certificate(cert);
        }

        let http = builder.build().map_err(|e| {
            TelemetryError::InvalidInput(format!("failed to build ClickHouse HTTP client: {e}"))
        })?;

        Ok(Self {
            http,
            endpoint,
            database,
            username: config.username.filter(|u| !u.trim().is_empty()),
            password: config.password,
            async_insert: config.async_insert,
        })
    }

    /// Returns the configured ClickHouse base endpoint URL.
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Returns the configured ClickHouse database name.
    pub fn database(&self) -> &str {
        &self.database
    }

    /// Returns whether ClickHouse `async_insert=1` is enabled for insert batches.
    pub fn async_insert(&self) -> bool {
        self.async_insert
    }

    fn query_url(&self) -> String {
        format!("{}/?database={}", self.endpoint, self.database)
    }

    fn insert_url(&self) -> String {
        if self.async_insert {
            format!(
                "{}/?database={}&async_insert=1&wait_for_async_insert=1",
                self.endpoint, self.database
            )
        } else {
            self.query_url()
        }
    }

    async fn post_sql(&self, payload: String) -> Result<String, TelemetryError> {
        self.post_sql_to_url(self.query_url(), payload).await
    }

    async fn post_insert_sql(&self, payload: String) -> Result<String, TelemetryError> {
        self.post_sql_to_url(self.insert_url(), payload).await
    }

    async fn post_sql_to_url(
        &self,
        url: String,
        payload: String,
    ) -> Result<String, TelemetryError> {
        let mut req = self
            .http
            .post(&url)
            .header(reqwest::header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(payload);

        if let Some(ref user) = self.username {
            req = req
                .basic_auth(user, self.password.as_deref())
                .header("X-ClickHouse-User", user);
            if let Some(ref pass) = self.password {
                req = req.header("X-ClickHouse-Key", pass);
            }
        }

        let mut resp = req.send().await.map_err(|e| TelemetryError::Upstream {
            target: url.clone(),
            reason: e.to_string(),
        })?;

        let status = resp.status();
        if !status.is_success() {
            let (err_bytes, truncated) =
                read_bounded_reqwest_body(&mut resp, MAX_CLICKHOUSE_ERROR_BODY_BYTES, &url).await?;
            let err_text = String::from_utf8_lossy(&err_bytes);
            let suffix = if truncated { " (truncated)" } else { "" };
            return Err(TelemetryError::Upstream {
                target: url,
                reason: format!(
                    "ClickHouse HTTP {}: {}{suffix}",
                    status.as_u16(),
                    err_text.trim()
                ),
            });
        }

        let (ok_bytes, truncated) =
            read_bounded_reqwest_body(&mut resp, MAX_CLICKHOUSE_RESPONSE_BYTES, &url).await?;
        if truncated {
            return Err(TelemetryError::PayloadTooLarge(format!(
                "ClickHouse response exceeded {MAX_CLICKHOUSE_RESPONSE_BYTES} byte limit"
            )));
        }
        String::from_utf8(ok_bytes).map_err(|e| {
            TelemetryError::InvalidPayload(format!("ClickHouse response is not valid UTF-8: {e}"))
        })
    }

    /// Executes every DDL statement in [`render_clickhouse_schema_sql`] (`otel_spans`,
    /// `otel_metrics`, `otel_logs`) against `POST {endpoint}/?database={db}`.
    pub async fn ensure_schema(&self) -> Result<(), TelemetryError> {
        let ddl = render_clickhouse_schema_sql();
        for stmt in split_sql_statements(&ddl) {
            self.post_sql(stmt).await?;
        }
        Ok(())
    }

    /// Serializes `spans` as newline-delimited `JSONEachRow` records and posts
    /// `INSERT INTO otel_spans FORMAT JSONEachRow\n...` to ClickHouse.
    pub async fn insert_spans(&self, spans: &[SpanRecord]) -> Result<(), TelemetryError> {
        if spans.is_empty() {
            return Ok(());
        }

        let mut payload = String::from("INSERT INTO otel_spans FORMAT JSONEachRow\n");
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
            let is_error = u8::from(span.is_error || span.status_code >= 500);
            let http_route = span
                .http_route
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let row = ClickHouseSpanRow {
                trace_id,
                span_id,
                service_name,
                operation_name: span.operation_name.trim(),
                http_route,
                status_code: span.status_code,
                duration_ms,
                is_error,
                attributes_json: serde_json::to_string(&span.attributes)?,
                recorded_at_utc: format_clickhouse_datetime64_ms(&span.recorded_at_utc),
            };
            payload.push_str(&serde_json::to_string(&row)?);
            payload.push('\n');
        }

        self.post_insert_sql(payload).await?;
        Ok(())
    }

    /// Serializes finite `samples` as newline-delimited `JSONEachRow` records and posts
    /// `INSERT INTO otel_metrics FORMAT JSONEachRow\n...` to ClickHouse.
    pub async fn insert_metrics(&self, samples: &[MetricSample]) -> Result<(), TelemetryError> {
        if samples.is_empty() {
            return Ok(());
        }

        let mut payload = String::from("INSERT INTO otel_metrics FORMAT JSONEachRow\n");
        let mut row_count = 0usize;

        for sample in samples {
            if !sample.value.is_finite() {
                continue;
            }
            let service_name = sample.service_name.trim();
            let metric_name = sample.metric_name.trim();
            if service_name.is_empty() || metric_name.is_empty() {
                return Err(TelemetryError::InvalidInput(
                    "metric service_name and metric_name must not be empty".to_string(),
                ));
            }
            let row = ClickHouseMetricRow {
                service_name,
                metric_name,
                labels_json: serde_json::to_string(&sample.labels)?,
                value: sample.value,
                recorded_at_utc: format_clickhouse_datetime64_ms(&sample.recorded_at_utc),
            };
            payload.push_str(&serde_json::to_string(&row)?);
            payload.push('\n');
            row_count += 1;
        }

        if row_count == 0 {
            return Ok(());
        }

        self.post_insert_sql(payload).await?;
        Ok(())
    }

    /// Serializes `logs` as newline-delimited `JSONEachRow` records and posts
    /// `INSERT INTO otel_logs FORMAT JSONEachRow\n...` to ClickHouse.
    pub async fn insert_logs(&self, logs: &[LogRecord]) -> Result<(), TelemetryError> {
        if logs.is_empty() {
            return Ok(());
        }

        let mut payload = String::from("INSERT INTO otel_logs FORMAT JSONEachRow\n");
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

            let row = ClickHouseLogRow {
                service_name,
                severity_text: severity,
                body: &log.body,
                trace_id,
                attributes_json: serde_json::to_string(&log.attributes)?,
                recorded_at_utc: format_clickhouse_datetime64_ms(&log.recorded_at_utc),
            };
            payload.push_str(&serde_json::to_string(&row)?);
            payload.push('\n');
        }

        self.post_insert_sql(payload).await?;
        Ok(())
    }

    /// Queries ClickHouse for the service SLO summary over `window_secs` using
    /// `count()`, `countIf(is_error = 1)`, and `quantileTDigest(0.50|0.95|0.99)(duration_ms)`
    /// (`FORMAT JSONEachRow`) with strict SQL identifier and string-literal escaping.
    pub async fn query_service_slo_summary(
        &self,
        service: &str,
        window_secs: u64,
    ) -> Result<ServiceSloSummary, TelemetryError> {
        let trimmed_service = service.trim();
        if trimmed_service.is_empty() {
            return Err(TelemetryError::InvalidInput(
                "service name must not be empty".to_string(),
            ));
        }
        let escaped_db = validate_clickhouse_identifier(&self.database)?;
        let escaped_service = escape_clickhouse_string_literal(trimmed_service)?;
        let clamped_window = window_secs.max(1);

        let sql = format!(
            "SELECT \
                count() AS total_spans, \
                countIf(is_error = 1) AS error_spans, \
                quantileTDigest(0.50)(duration_ms) AS p50_ms, \
                quantileTDigest(0.95)(duration_ms) AS p95_ms, \
                quantileTDigest(0.99)(duration_ms) AS p99_ms, \
                topKIf(1)(ifNull(http_route, ''), is_error = 1 AND http_route IS NOT NULL AND http_route != '') AS top_failing_routes \
             FROM {escaped_db}.otel_spans \
             WHERE service_name = {escaped_service} \
               AND recorded_at_utc >= now64(3, 'UTC') - INTERVAL {clamped_window} SECOND \
             FORMAT JSONEachRow"
        );

        let raw = self.post_sql(sql).await?;
        let first_line = raw.lines().map(str::trim).find(|line| !line.is_empty());

        let Some(json_line) = first_line else {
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
        };

        let row: Value = serde_json::from_str(json_line).map_err(|e| {
            TelemetryError::InvalidPayload(format!("invalid ClickHouse JSONEachRow response: {e}"))
        })?;
        let Some(obj) = row.as_object() else {
            return Err(TelemetryError::InvalidPayload(
                "ClickHouse JSONEachRow row must be a JSON object".to_string(),
            ));
        };

        let total_spans = extract_ch_u64(obj.get("total_spans")).unwrap_or(0);
        let error_spans = extract_ch_u64(obj.get("error_spans")).unwrap_or(0);
        let error_rate = if total_spans == 0 {
            0.0
        } else {
            extract_ch_f64(obj.get("error_rate"))
                .unwrap_or_else(|| (error_spans as f64) / (total_spans as f64))
                .clamp(0.0, 1.0)
        };

        let (p50_ms, p95_ms, p99_ms) = if total_spans == 0 {
            (0.0, 0.0, 0.0)
        } else {
            (
                extract_ch_f64(obj.get("p50_ms")).unwrap_or(0.0),
                extract_ch_f64(obj.get("p95_ms")).unwrap_or(0.0),
                extract_ch_f64(obj.get("p99_ms")).unwrap_or(0.0),
            )
        };

        let top_failing_route = obj
            .get("top_failing_route")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                obj.get("top_failing_routes")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.first())
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            });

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
}

/// Validates a ClickHouse base endpoint URL:
/// - Rejects empty URLs, query strings (`?`), fragments (`#`), and embedded credentials.
/// - Requires `https://` for all non-loopback hosts (`http://` is permitted only for loopback).
pub fn validate_clickhouse_endpoint(raw: &str) -> Result<String, TelemetryError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(TelemetryError::InvalidInput(
            "ClickHouse endpoint must not be empty".to_string(),
        ));
    }
    if trimmed.contains('?') || trimmed.contains('#') {
        return Err(TelemetryError::InvalidInput(
            "ClickHouse endpoint must not contain query (`?`) or fragment (`#`) components"
                .to_string(),
        ));
    }
    let parsed = Url::parse(trimmed).map_err(|e| {
        TelemetryError::InvalidInput(format!("invalid ClickHouse endpoint URL `{trimmed}`: {e}"))
    })?;
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(TelemetryError::InvalidInput(
            "ClickHouse endpoint must not contain query or fragment components".to_string(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(TelemetryError::InvalidInput(
            "ClickHouse endpoint must not embed credentials in URL; use ClickHouseConfig::with_auth"
                .to_string(),
        ));
    }
    let host = parsed.host_str().ok_or_else(|| {
        TelemetryError::InvalidInput(format!("ClickHouse endpoint `{trimmed}` is missing a host"))
    })?;
    let host_unbracketed = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    let is_loopback = host_unbracketed.eq_ignore_ascii_case("localhost")
        || host_unbracketed
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());

    match parsed.scheme() {
        "https" => {}
        "http" if is_loopback => {}
        "http" => {
            return Err(TelemetryError::InvalidInput(format!(
                "ClickHouse non-loopback endpoint `{trimmed}` must use https://"
            )));
        }
        other => {
            return Err(TelemetryError::InvalidInput(format!(
                "unsupported ClickHouse endpoint scheme `{other}` (expected https or loopback http)"
            )));
        }
    }

    Ok(trimmed.trim_end_matches('/').to_string())
}

async fn read_bounded_reqwest_body(
    resp: &mut reqwest::Response,
    max_bytes: usize,
    url: &str,
) -> Result<(Vec<u8>, bool), TelemetryError> {
    let mut buf = Vec::new();
    let mut truncated = false;
    while let Some(chunk) = resp.chunk().await.map_err(|e| TelemetryError::Upstream {
        target: url.to_string(),
        reason: e.to_string(),
    })? {
        let remaining = max_bytes.saturating_sub(buf.len());
        if chunk.len() > remaining {
            buf.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        buf.extend_from_slice(&chunk);
    }
    Ok((buf, truncated))
}

/// Validates a strict ClickHouse SQL identifier (`[A-Za-z_][A-Za-z0-9_]*`).
pub fn validate_clickhouse_identifier(raw: &str) -> Result<String, TelemetryError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(TelemetryError::InvalidInput(
            "ClickHouse SQL identifier must not be empty".to_string(),
        ));
    }
    let mut bytes = trimmed.bytes();
    let first = bytes.next().unwrap_or(b'0');
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return Err(TelemetryError::InvalidInput(format!(
            "invalid ClickHouse SQL identifier `{trimmed}`"
        )));
    }
    if !bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(TelemetryError::InvalidInput(format!(
            "invalid ClickHouse SQL identifier `{trimmed}`"
        )));
    }
    Ok(trimmed.to_string())
}

/// Escapes a string value as a single-quoted ClickHouse SQL string literal (`'...'`),
/// rejecting embedded NUL bytes.
pub fn escape_clickhouse_string_literal(raw: &str) -> Result<String, TelemetryError> {
    if raw.contains('\0') {
        return Err(TelemetryError::InvalidInput(
            "ClickHouse string literal must not contain NUL bytes".to_string(),
        ));
    }
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('\'');
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('\'');
    Ok(out)
}

fn split_sql_statements(ddl: &str) -> Vec<String> {
    let mut stripped = String::with_capacity(ddl.len());
    for line in ddl.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("--") {
            continue;
        }
        stripped.push_str(line);
        stripped.push('\n');
    }

    stripped
        .split(';')
        .map(str::trim)
        .filter(|stmt| !stmt.is_empty())
        .map(|stmt| format!("{stmt};"))
        .collect()
}

fn format_clickhouse_datetime64_ms(raw_rfc3339: &str) -> String {
    let dt = DateTime::parse_from_rfc3339(raw_rfc3339.trim())
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());
    dt.format("%Y-%m-%d %H:%M:%S%.3f").to_string()
}

fn extract_ch_u64(val: Option<&Value>) -> Option<u64> {
    let v = val?;
    if let Some(n) = v.as_u64() {
        return Some(n);
    }
    if let Some(s) = v.as_str() {
        return s.trim().parse::<u64>().ok();
    }
    None
}

fn extract_ch_f64(val: Option<&Value>) -> Option<f64> {
    let v = val?;
    if let Some(f) = v.as_f64() {
        return f.is_finite().then_some(f);
    }
    if let Some(s) = v.as_str() {
        if let Ok(f) = s.trim().parse::<f64>() {
            return f.is_finite().then_some(f);
        }
    }
    None
}
