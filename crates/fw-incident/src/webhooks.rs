//! Multi-provider inbound alert HMAC-SHA256 signature verification and payload
//! normalization for PagerDuty v3, Datadog Monitor Webhooks, OpenTelemetry
//! Alert Envelopes, and direct [`IncidentAlert`] JSON payloads.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Mutex;

use chrono::{DateTime, SecondsFormat, Utc};
use fw_protocol::{sha256_hex, AlertSource, IncidentAlert};
use hmac::{Hmac, Mac};
use serde_json::{Map, Value};
use sha2::Sha256;
use subtle::{Choice, ConstantTimeEq};

use crate::IncidentError;

type HmacSha256 = Hmac<Sha256>;
const DEFAULT_WEBHOOK_REPLAY_CAPACITY: usize = 8_192;

/// Verifies an inbound webhook HMAC-SHA256 signature header against `body` using
/// constant-time comparison (`subtle::ConstantTimeEq`).
///
/// Accepts `v1=<hex>` (PagerDuty v3, including comma-separated rotation lists),
/// `sha256=<hex>`, or raw `<hex>` SHA-256 digests.
pub fn verify_webhook_hmac(secret: &[u8], header_value: &str, body: &[u8]) -> bool {
    verify_webhook_hmac_digest(secret, header_value, body).is_some()
}

fn verify_webhook_hmac_digest(secret: &[u8], header_value: &str, body: &[u8]) -> Option<String> {
    if secret.is_empty() || header_value.trim().is_empty() {
        return None;
    }

    let Ok(mut mac) = HmacSha256::new_from_slice(secret) else {
        return None;
    };
    mac.update(body);
    let expected = mac.finalize().into_bytes();

    let mut matched = Choice::from(0u8);
    for raw_part in header_value.split(',') {
        let token = raw_part.trim();
        if token.is_empty() {
            continue;
        }
        let hex_part = strip_signature_prefix(token);
        let Ok(provided) = hex::decode(hex_part) else {
            continue;
        };
        if provided.len() == expected.len() {
            matched |= provided.as_slice().ct_eq(expected.as_slice());
        }
    }

    bool::from(matched).then(|| hex::encode(expected))
}

fn parse_webhook_timestamp_epoch(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(epoch) = trimmed.parse::<i64>() {
        return Some(epoch);
    }
    DateTime::parse_from_rfc3339(trimmed)
        .ok()
        .map(|dt| dt.with_timezone(&Utc).timestamp())
}

/// Verifies an inbound alert webhook HMAC-SHA256 signature AND enforces timestamp freshness
/// within `max_skew_secs` of `now_epoch_secs`.
///
/// Accepts `timestamp_header` as Unix epoch seconds or RFC 3339 UTC timestamp.
pub fn verify_webhook_hmac_with_freshness(
    secret: &[u8],
    timestamp_header: &str,
    signature_header: &str,
    body: &[u8],
    max_skew_secs: i64,
    now_epoch_secs: i64,
) -> bool {
    let Some(ts) = parse_webhook_timestamp_epoch(timestamp_header) else {
        return false;
    };
    if (now_epoch_secs.saturating_sub(ts)).abs() > max_skew_secs.max(0) {
        return false;
    }
    verify_webhook_hmac(secret, signature_header, body)
}

#[derive(Default)]
struct WebhookReplayCacheState {
    seen: HashMap<String, (i64, u64)>,
    by_expiry: BTreeSet<(i64, u64, String)>,
    next_seq: u64,
}

/// Thread-safe bounded replay cache preventing re-processing of captured inbound alert webhooks
/// within the configured timestamp freshness window.
pub struct WebhookReplayGuard {
    max_entries: usize,
    seen: Mutex<WebhookReplayCacheState>,
}

impl Default for WebhookReplayGuard {
    fn default() -> Self {
        Self::new(DEFAULT_WEBHOOK_REPLAY_CAPACITY)
    }
}

impl std::fmt::Debug for WebhookReplayGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebhookReplayGuard")
            .field("max_entries", &self.max_entries)
            .finish_non_exhaustive()
    }
}

impl WebhookReplayGuard {
    /// Creates a bounded replay guard retaining up to `max_entries` recent webhook signatures.
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            seen: Mutex::new(WebhookReplayCacheState::default()),
        }
    }

    /// Verifies timestamp freshness + HMAC signature and rejects any replayed
    /// canonical `(timestamp_epoch, hmac_digest)` pair already accepted within `max_skew_secs`.
    pub fn verify_and_record(
        &self,
        secret: &[u8],
        timestamp_header: &str,
        signature_header: &str,
        body: &[u8],
        max_skew_secs: i64,
        now_epoch_secs: i64,
    ) -> bool {
        let Some(ts) = parse_webhook_timestamp_epoch(timestamp_header) else {
            return false;
        };
        let skew = max_skew_secs.max(0);
        if (now_epoch_secs.saturating_sub(ts)).abs() > skew {
            return false;
        }
        let Some(canonical_digest) = verify_webhook_hmac_digest(secret, signature_header, body)
        else {
            return false;
        };

        let key = sha256_hex(format!("{ts}:{canonical_digest}").as_bytes());
        let Ok(mut state) = self.seen.lock() else {
            return false;
        };

        let cutoff = now_epoch_secs.saturating_sub(skew);
        while let Some((oldest_ts, _, _)) = state.by_expiry.first() {
            if *oldest_ts < cutoff {
                if let Some((_, _, expired_key)) = state.by_expiry.pop_first() {
                    state.seen.remove(&expired_key);
                }
            } else {
                break;
            }
        }

        if state.seen.contains_key(&key) {
            return false;
        }

        while state.seen.len() >= self.max_entries {
            if let Some((_, _, evict_key)) = state.by_expiry.pop_first() {
                state.seen.remove(&evict_key);
            } else {
                break;
            }
        }

        let seq = state.next_seq;
        state.next_seq = state.next_seq.wrapping_add(1);
        state.seen.insert(key.clone(), (ts, seq));
        state.by_expiry.insert((ts, seq, key));
        true
    }
}

fn strip_signature_prefix(token: &str) -> &str {
    if token
        .get(..3)
        .is_some_and(|p| p.eq_ignore_ascii_case("v1="))
    {
        token.get(3..).unwrap_or("")
    } else if token
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("sha256="))
    {
        token.get(7..).unwrap_or("")
    } else {
        token
    }
}

/// Parses and normalizes an inbound JSON webhook into an [`IncidentAlert`].
///
/// When `source_hint` is `Some(source)`, parses according to that provider format
/// (also accepting pre-normalized [`IncidentAlert`] JSON with a matching `source`).
/// When `source_hint` is `None`, auto-detects between:
/// 1. **PagerDuty v3** (`event` envelope),
/// 2. **Datadog Monitor Webhook** (`alert_id` / `last_updated`),
/// 3. **OpenTelemetry Alert Envelope** (`resource` / `severity_text`), and
/// 4. **Direct [`IncidentAlert`] JSON**.
pub fn parse_alert_webhook(
    source_hint: Option<AlertSource>,
    raw_json: &str,
) -> Result<IncidentAlert, IncidentError> {
    let root: Value = serde_json::from_str(raw_json)
        .map_err(|e| IncidentError::InvalidWebhook(format!("invalid JSON: {e}")))?;

    let Some(obj) = root.as_object() else {
        return Err(IncidentError::InvalidWebhook(
            "webhook root payload must be a JSON object".to_string(),
        ));
    };

    let alert = match source_hint {
        Some(AlertSource::PagerDuty) => {
            if obj.contains_key("event") {
                parse_pagerduty_v3(obj)?
            } else if is_direct_incident_alert(obj, Some(AlertSource::PagerDuty)) {
                parse_direct_alert(&root, AlertSource::PagerDuty)?
            } else {
                parse_pagerduty_v3(obj)?
            }
        }
        Some(AlertSource::Datadog) => {
            if is_direct_incident_alert(obj, Some(AlertSource::Datadog))
                && !obj.contains_key("alert_id")
                && !obj.contains_key("last_updated")
            {
                parse_direct_alert(&root, AlertSource::Datadog)?
            } else {
                parse_datadog_webhook(obj)?
            }
        }
        Some(AlertSource::OpenTelemetry) => {
            if is_direct_incident_alert(obj, Some(AlertSource::OpenTelemetry))
                && !obj.contains_key("resource")
                && !obj.contains_key("severity_text")
            {
                parse_direct_alert(&root, AlertSource::OpenTelemetry)?
            } else {
                parse_otel_envelope(obj)?
            }
        }
        Some(AlertSource::Generic) => parse_direct_alert(&root, AlertSource::Generic)?,
        None => {
            if obj.contains_key("event") {
                parse_pagerduty_v3(obj)?
            } else if obj.contains_key("resource") || obj.contains_key("severity_text") {
                parse_otel_envelope(obj)?
            } else if obj.contains_key("alert_id") || obj.contains_key("last_updated") {
                parse_datadog_webhook(obj)?
            } else if obj.contains_key("incident_id") && obj.contains_key("triggered_at_utc") {
                parse_direct_alert(&root, AlertSource::Generic)?
            } else {
                return Err(IncidentError::InvalidWebhook(
                    "unable to auto-detect alert provider from JSON keys".to_string(),
                ));
            }
        }
    };

    validate_alert(alert)
}

fn is_direct_incident_alert(obj: &Map<String, Value>, expected: Option<AlertSource>) -> bool {
    if !obj.contains_key("incident_id") || !obj.contains_key("triggered_at_utc") {
        return false;
    }
    match (expected, obj.get("source")) {
        (Some(exp), Some(src_val)) => serde_json::from_value::<AlertSource>(src_val.clone())
            .map(|parsed| parsed == exp)
            .unwrap_or(false),
        _ => true,
    }
}

fn parse_pagerduty_v3(root: &Map<String, Value>) -> Result<IncidentAlert, IncidentError> {
    let event = root
        .get("event")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            IncidentError::InvalidWebhook("PagerDuty v3 payload missing `event` object".to_string())
        })?;

    let data = event
        .get("data")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            IncidentError::InvalidWebhook(
                "PagerDuty v3 payload missing `event.data` object".to_string(),
            )
        })?;

    let incident_id = extract_string_or_int(data.get("id"))
        .or_else(|| extract_string_or_int(data.get("number")))
        .ok_or_else(|| {
            IncidentError::InvalidWebhook("PagerDuty v3 payload missing `event.data.id`".into())
        })?;

    let title = extract_non_empty_str(data.get("title"))
        .or_else(|| extract_non_empty_str(data.get("summary")))
        .ok_or_else(|| {
            IncidentError::InvalidWebhook("PagerDuty v3 payload missing `event.data.title`".into())
        })?;

    let service_obj = data.get("service").and_then(Value::as_object);
    let service = service_obj
        .and_then(|s| {
            extract_non_empty_str(s.get("summary"))
                .or_else(|| extract_non_empty_str(s.get("name")))
                .or_else(|| extract_non_empty_str(s.get("id")))
        })
        .or_else(|| extract_non_empty_str(data.get("service")))
        .ok_or_else(|| {
            IncidentError::InvalidWebhook(
                "PagerDuty v3 payload missing `event.data.service.summary`".into(),
            )
        })?;

    let raw_ts = event
        .get("occurred_at")
        .or_else(|| data.get("created_at"))
        .ok_or_else(|| {
            IncidentError::InvalidWebhook("PagerDuty v3 payload missing `event.occurred_at`".into())
        })?;
    let triggered_at_utc = normalize_timestamp_value(raw_ts)?;

    let custom_details = data.get("custom_details").and_then(Value::as_object);
    let failing_route = extract_non_empty_str(data.get("failing_route"))
        .or_else(|| extract_non_empty_str(data.get("route")))
        .or_else(|| {
            custom_details.and_then(|cd| {
                extract_non_empty_str(cd.get("failing_route"))
                    .or_else(|| extract_non_empty_str(cd.get("route")))
            })
        });

    let error_rate_pct = extract_f64(data.get("error_rate_pct"))
        .or_else(|| custom_details.and_then(|cd| extract_f64(cd.get("error_rate_pct"))));

    let mut metadata = BTreeMap::new();
    if let Some(event_type) = extract_non_empty_str(event.get("event_type")) {
        metadata.insert("event_type".to_string(), event_type);
    }
    if let Some(urgency) = extract_non_empty_str(data.get("urgency")) {
        metadata.insert("urgency".to_string(), urgency);
    }
    if let Some(html_url) = extract_non_empty_str(data.get("html_url")) {
        metadata.insert("html_url".to_string(), html_url);
    }
    if let Some(svc_id) = service_obj.and_then(|s| extract_non_empty_str(s.get("id"))) {
        metadata.insert("service_id".to_string(), svc_id);
    }

    Ok(IncidentAlert {
        incident_id,
        source: AlertSource::PagerDuty,
        service,
        title,
        triggered_at_utc,
        failing_route,
        error_rate_pct,
        metadata,
    })
}

fn parse_datadog_webhook(root: &Map<String, Value>) -> Result<IncidentAlert, IncidentError> {
    let incident_id = extract_string_or_int(root.get("alert_id"))
        .or_else(|| extract_string_or_int(root.get("id")))
        .ok_or_else(|| {
            IncidentError::InvalidWebhook("Datadog payload missing `alert_id`".into())
        })?;

    let title = extract_non_empty_str(root.get("title"))
        .or_else(|| extract_non_empty_str(root.get("alert_title")))
        .or_else(|| extract_non_empty_str(root.get("event_title")))
        .ok_or_else(|| IncidentError::InvalidWebhook("Datadog payload missing `title`".into()))?;

    let tags = extract_tags(root.get("tags"));
    let mut metadata = BTreeMap::new();
    let mut tag_service: Option<String> = None;
    let mut tag_route: Option<String> = None;
    let mut tag_error_rate: Option<f64> = None;

    if !tags.is_empty() {
        metadata.insert("tags".to_string(), tags.join(","));
    }
    for tag in &tags {
        if let Some((k, v)) = tag.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if !key.is_empty() && !val.is_empty() {
                metadata.insert(format!("tag.{key}"), val.to_string());
                match key {
                    "service" if tag_service.is_none() => tag_service = Some(val.to_string()),
                    "route" | "failing_route" | "http.route" if tag_route.is_none() => {
                        tag_route = Some(val.to_string());
                    }
                    "error_rate_pct" if tag_error_rate.is_none() => {
                        tag_error_rate = val.parse::<f64>().ok();
                    }
                    _ => {}
                }
            }
        }
    }

    let service = extract_non_empty_str(root.get("service"))
        .or(tag_service)
        .ok_or_else(|| IncidentError::InvalidWebhook("Datadog payload missing `service`".into()))?;

    let raw_ts = root
        .get("last_updated")
        .or_else(|| root.get("triggered_at_utc"))
        .or_else(|| root.get("timestamp"))
        .or_else(|| root.get("date"))
        .ok_or_else(|| {
            IncidentError::InvalidWebhook("Datadog payload missing `last_updated`".into())
        })?;
    let triggered_at_utc = normalize_timestamp_value(raw_ts)?;

    let failing_route = extract_non_empty_str(root.get("failing_route"))
        .or_else(|| extract_non_empty_str(root.get("route")))
        .or(tag_route);

    let error_rate_pct = extract_f64(root.get("error_rate_pct")).or(tag_error_rate);

    if let Some(priority) = extract_non_empty_str(root.get("priority")) {
        metadata.insert("priority".to_string(), priority);
    }
    if let Some(transition) = extract_non_empty_str(root.get("alert_transition")) {
        metadata.insert("alert_transition".to_string(), transition);
    }

    Ok(IncidentAlert {
        incident_id,
        source: AlertSource::Datadog,
        service,
        title,
        triggered_at_utc,
        failing_route,
        error_rate_pct,
        metadata,
    })
}

fn parse_otel_envelope(root: &Map<String, Value>) -> Result<IncidentAlert, IncidentError> {
    let incident_id = extract_string_or_int(root.get("incident_id"))
        .or_else(|| extract_string_or_int(root.get("alert_id")))
        .ok_or_else(|| {
            IncidentError::InvalidWebhook("OpenTelemetry payload missing `incident_id`".into())
        })?;

    let service = extract_otel_service(root.get("resource"))
        .or_else(|| extract_non_empty_str(root.get("service")))
        .ok_or_else(|| {
            IncidentError::InvalidWebhook(
                "OpenTelemetry payload missing `resource[\"service.name\"]`".into(),
            )
        })?;

    let raw_ts = root
        .get("timestamp")
        .or_else(|| root.get("triggered_at_utc"))
        .or_else(|| root.get("observed_timestamp"))
        .ok_or_else(|| {
            IncidentError::InvalidWebhook("OpenTelemetry payload missing `timestamp`".into())
        })?;
    let triggered_at_utc = normalize_timestamp_value(raw_ts)?;

    let severity_text = extract_non_empty_str(root.get("severity_text"));
    let failing_route = extract_non_empty_str(root.get("route"))
        .or_else(|| extract_non_empty_str(root.get("failing_route")))
        .or_else(|| {
            root.get("attributes")
                .and_then(Value::as_object)
                .and_then(|attrs| {
                    extract_non_empty_str(attrs.get("http.route"))
                        .or_else(|| extract_non_empty_str(attrs.get("route")))
                })
        });

    let title = extract_non_empty_str(root.get("title"))
        .or_else(|| extract_non_empty_str(root.get("body")))
        .or_else(|| extract_non_empty_str(root.get("message")))
        .unwrap_or_else(|| match (&severity_text, &failing_route) {
            (Some(sev), Some(route)) => format!("[{sev}] {service} alert on {route}"),
            (None, Some(route)) => format!("{service} alert on {route}"),
            (Some(sev), None) => format!("[{sev}] {service} incident {incident_id}"),
            (None, None) => format!("{service} incident {incident_id}"),
        });

    let error_rate_pct = extract_f64(root.get("error_rate_pct")).or_else(|| {
        root.get("attributes")
            .and_then(Value::as_object)
            .and_then(|attrs| extract_f64(attrs.get("error_rate_pct")))
    });

    let mut metadata = BTreeMap::new();
    if let Some(sev) = severity_text {
        metadata.insert("severity_text".to_string(), sev);
    }
    if let Some(trace_id) = extract_non_empty_str(root.get("trace_id")) {
        metadata.insert("trace_id".to_string(), trace_id);
    }

    Ok(IncidentAlert {
        incident_id,
        source: AlertSource::OpenTelemetry,
        service,
        title,
        triggered_at_utc,
        failing_route,
        error_rate_pct,
        metadata,
    })
}

fn extract_otel_service(resource_val: Option<&Value>) -> Option<String> {
    let res_obj = resource_val?.as_object()?;
    if let Some(svc) = extract_non_empty_str(res_obj.get("service.name"))
        .or_else(|| extract_non_empty_str(res_obj.get("service_name")))
    {
        return Some(svc);
    }
    if let Some(attrs) = res_obj.get("attributes") {
        if let Some(attr_map) = attrs.as_object() {
            if let Some(svc) = extract_non_empty_str(attr_map.get("service.name")) {
                return Some(svc);
            }
        } else if let Some(attr_arr) = attrs.as_array() {
            for entry in attr_arr {
                let Some(entry_obj) = entry.as_object() else {
                    continue;
                };
                if entry_obj.get("key").and_then(Value::as_str) == Some("service.name") {
                    if let Some(val_obj) = entry_obj.get("value").and_then(Value::as_object) {
                        if let Some(svc) = extract_non_empty_str(val_obj.get("stringValue")) {
                            return Some(svc);
                        }
                    }
                    if let Some(svc) = extract_non_empty_str(entry_obj.get("value")) {
                        return Some(svc);
                    }
                }
            }
        }
    }
    None
}

fn parse_direct_alert(
    root: &Value,
    default_source: AlertSource,
) -> Result<IncidentAlert, IncidentError> {
    let mut cloned = root.clone();
    if let Some(obj) = cloned.as_object_mut() {
        if !obj.contains_key("source") {
            let src_val = serde_json::to_value(default_source)?;
            obj.insert("source".to_string(), src_val);
        }
    }
    let mut alert: IncidentAlert = serde_json::from_value(cloned).map_err(|e| {
        IncidentError::InvalidWebhook(format!("invalid IncidentAlert payload: {e}"))
    })?;
    alert.triggered_at_utc =
        normalize_timestamp_value(&Value::String(alert.triggered_at_utc.clone()))?;
    Ok(alert)
}

fn validate_alert(mut alert: IncidentAlert) -> Result<IncidentAlert, IncidentError> {
    alert.incident_id = alert.incident_id.trim().to_string();
    alert.service = alert.service.trim().to_string();
    alert.title = alert.title.trim().to_string();
    alert.triggered_at_utc = alert.triggered_at_utc.trim().to_string();
    alert.failing_route = alert
        .failing_route
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty());

    if alert.incident_id.is_empty() {
        return Err(IncidentError::InvalidWebhook(
            "`incident_id` must not be empty".to_string(),
        ));
    }
    if alert.service.is_empty() {
        return Err(IncidentError::InvalidWebhook(
            "`service` must not be empty".to_string(),
        ));
    }
    if alert.title.is_empty() {
        return Err(IncidentError::InvalidWebhook(
            "`title` must not be empty".to_string(),
        ));
    }
    DateTime::parse_from_rfc3339(&alert.triggered_at_utc).map_err(|e| {
        IncidentError::InvalidTimestamp {
            timestamp: alert.triggered_at_utc.clone(),
            reason: e.to_string(),
        }
    })?;

    Ok(alert)
}

fn extract_non_empty_str(val: Option<&Value>) -> Option<String> {
    let s = val?.as_str()?.trim();
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

fn extract_string_or_int(val: Option<&Value>) -> Option<String> {
    match val? {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Value::Number(n) => n
            .as_i64()
            .map(|i| i.to_string())
            .or_else(|| n.as_u64().map(|u| u.to_string())),
        _ => None,
    }
}

fn extract_f64(val: Option<&Value>) -> Option<f64> {
    match val? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn extract_tags(val: Option<&Value>) -> Vec<String> {
    match val {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect(),
        Some(Value::String(csv)) => csv
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

fn normalize_timestamp_value(val: &Value) -> Result<String, IncidentError> {
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            if DateTime::parse_from_rfc3339(trimmed).is_ok() {
                return Ok(trimmed.to_string());
            }
            if let Ok(epoch) = trimmed.parse::<i64>() {
                return epoch_to_rfc3339(epoch, trimmed);
            }
            Err(IncidentError::InvalidTimestamp {
                timestamp: trimmed.to_string(),
                reason: "expected RFC3339 timestamp or Unix epoch".to_string(),
            })
        }
        Value::Number(n) => {
            if let Some(epoch) = n.as_i64() {
                epoch_to_rfc3339(epoch, &n.to_string())
            } else {
                Err(IncidentError::InvalidTimestamp {
                    timestamp: n.to_string(),
                    reason: "unsupported numeric timestamp".to_string(),
                })
            }
        }
        other => Err(IncidentError::InvalidTimestamp {
            timestamp: other.to_string(),
            reason: "timestamp must be a string or integer".to_string(),
        }),
    }
}

fn epoch_to_rfc3339(raw_epoch: i64, original: &str) -> Result<String, IncidentError> {
    let mag = raw_epoch.unsigned_abs();
    let dt = if mag >= 100_000_000_000_000_000 {
        DateTime::<Utc>::from_timestamp_nanos(raw_epoch)
    } else if mag >= 100_000_000_000_000 {
        DateTime::<Utc>::from_timestamp_micros(raw_epoch).ok_or_else(|| {
            IncidentError::InvalidTimestamp {
                timestamp: original.to_string(),
                reason: "out-of-range microsecond timestamp".to_string(),
            }
        })?
    } else if mag >= 100_000_000_000 {
        DateTime::<Utc>::from_timestamp_millis(raw_epoch).ok_or_else(|| {
            IncidentError::InvalidTimestamp {
                timestamp: original.to_string(),
                reason: "out-of-range millisecond timestamp".to_string(),
            }
        })?
    } else {
        DateTime::<Utc>::from_timestamp(raw_epoch, 0).ok_or_else(|| {
            IncidentError::InvalidTimestamp {
                timestamp: original.to_string(),
                reason: "out-of-range second timestamp".to_string(),
            }
        })?
    };
    Ok(dt.to_rfc3339_opts(SecondsFormat::Secs, true))
}
