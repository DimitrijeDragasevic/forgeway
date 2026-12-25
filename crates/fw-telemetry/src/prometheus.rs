//! Complete Prometheus text exposition format parser (`# HELP`, `# TYPE`, labeled metrics,
//! optional timestamps, safe `NaN`/`+Inf`/`-Inf` handling) and async HTTP scraper
//! (`product-plan.md §3.10`).

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use bytes::Bytes;
use chrono::{DateTime, SecondsFormat, Utc};
use fw_protocol::now_utc_rfc3339;
use http::header::{ACCEPT, CONNECTION, HOST};
use http::{Method, Request, Uri};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use tokio::net::{lookup_host, TcpStream};

use crate::store::{MetricPoint, TelemetryStore};
use crate::TelemetryError;

/// Maximum permitted HTTP response body when scraping a Prometheus `/metrics` endpoint (16 MiB).
pub const MAX_PROMETHEUS_SCRAPE_BYTES: usize = 16 * 1024 * 1024;

/// Maximum connect/read duration permitted for a single Prometheus scrape request (15s).
pub const PROMETHEUS_SCRAPE_TIMEOUT: Duration = Duration::from_secs(15);

/// Floating-point classification for a parsed Prometheus sample value.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrometheusValueKind {
    Finite(f64),
    NaN,
    PosInf,
    NegInf,
}

/// Parsed Prometheus sample prior to finite-only filtering for SQLite/JSON storage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrometheusRawSample {
    pub service_name: String,
    pub metric_name: String,
    pub labels: BTreeMap<String, String>,
    pub value: PrometheusValueKind,
    pub recorded_at_utc: String,
}

/// Structured output from parsing a full Prometheus text exposition document, including
/// `# HELP` / `# TYPE` metadata and both raw (`NaN`/`±Inf`-preserving) and finite [`MetricPoint`]s.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PrometheusExposition {
    pub help_by_metric: BTreeMap<String, String>,
    pub type_by_metric: BTreeMap<String, String>,
    pub raw_samples: Vec<PrometheusRawSample>,
    pub finite_points: Vec<MetricPoint>,
    pub non_finite_skipped: usize,
}

/// Parses Prometheus text exposition format (0.0.4 / OpenMetrics text) into finite
/// [`MetricPoint`]s ready for [`TelemetryStore::insert_metrics`].
///
/// Safely recognizes `NaN`, `+Inf`, `Inf`, and `-Inf` sample values without failing the
/// scrape or poisoning SQLite `NOT NULL` / JSON serialization. Use [`parse_prometheus_exposition`]
/// when inspecting raw non-finite samples or `# HELP` / `# TYPE` metadata directly.
pub fn parse_prometheus_text(
    raw: &str,
    default_service: &str,
) -> Result<Vec<MetricPoint>, TelemetryError> {
    Ok(parse_prometheus_exposition(raw, default_service)?.finite_points)
}

/// Parses Prometheus text exposition format into full [`PrometheusExposition`] metadata and samples.
pub fn parse_prometheus_exposition(
    raw: &str,
    default_service: &str,
) -> Result<PrometheusExposition, TelemetryError> {
    let fallback_service = {
        let trimmed = default_service.trim();
        if trimmed.is_empty() {
            "default"
        } else {
            trimmed
        }
    };

    let default_now = now_utc_rfc3339();
    let mut exposition = PrometheusExposition::default();

    for (line_idx, raw_line) in raw.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }

        if let Some(comment_body) = line.strip_prefix('#') {
            let trimmed_comment = comment_body.trim_start();
            if let Some(rest) = strip_keyword_ws(trimmed_comment, "HELP") {
                if let Some((metric_name, help_text)) = split_first_token(rest) {
                    exposition
                        .help_by_metric
                        .insert(metric_name.to_string(), unescape_help_text(help_text));
                }
            } else if let Some(rest) = strip_keyword_ws(trimmed_comment, "TYPE") {
                if let Some((metric_name, kind_text)) = split_first_token(rest) {
                    if let Some((metric_type, _)) = split_first_token(kind_text) {
                        exposition
                            .type_by_metric
                            .insert(metric_name.to_string(), metric_type.to_string());
                    } else if !kind_text.is_empty() {
                        exposition
                            .type_by_metric
                            .insert(metric_name.to_string(), kind_text.to_string());
                    }
                }
            } else if trimmed_comment == "EOF" {
                break;
            }
            continue;
        }

        let sample = parse_sample_line(line, line_idx + 1, fallback_service, &default_now)?;
        if let PrometheusValueKind::Finite(val) = sample.value {
            exposition.finite_points.push(MetricPoint {
                service_name: sample.service_name.clone(),
                metric_name: sample.metric_name.clone(),
                labels: sample.labels.clone(),
                value: val,
                recorded_at_utc: sample.recorded_at_utc.clone(),
            });
        } else {
            exposition.non_finite_skipped += 1;
        }
        exposition.raw_samples.push(sample);
    }

    Ok(exposition)
}

/// Scrapes a live HTTP Prometheus `/metrics` endpoint and writes all finite metric points
/// into `store`, returning the count of ingested points.
pub async fn scrape_prometheus_endpoint(
    url: &str,
    default_service: &str,
    store: &TelemetryStore,
) -> Result<usize, TelemetryError> {
    let body_bytes = fetch_http1_get(url).await?;
    let body_text = std::str::from_utf8(&body_bytes).map_err(|e| {
        TelemetryError::InvalidPayload(format!("Prometheus response is not valid UTF-8: {e}"))
    })?;
    let points = parse_prometheus_text(body_text, default_service)?;
    store.insert_metrics(&points)
}

fn strip_keyword_ws<'a>(input: &'a str, keyword: &str) -> Option<&'a str> {
    let rest = input.strip_prefix(keyword)?;
    if rest.starts_with(char::is_whitespace) {
        Some(rest.trim_start())
    } else {
        None
    }
}

fn split_first_token(input: &str) -> Option<(&str, &str)> {
    let trimmed = input.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.find(char::is_whitespace) {
        Some(pos) => Some((&trimmed[..pos], trimmed[pos..].trim_start())),
        None => Some((trimmed, "")),
    }
}

fn unescape_help_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn parse_sample_line(
    line: &str,
    line_num: usize,
    fallback_service: &str,
    default_now: &str,
) -> Result<PrometheusRawSample, TelemetryError> {
    let bytes = line.as_bytes();
    let mut idx = 0usize;

    while idx < bytes.len() && is_metric_name_byte(bytes[idx], idx == 0) {
        idx += 1;
    }

    if idx == 0 {
        return Err(TelemetryError::InvalidPayload(format!(
            "line {line_num}: missing or invalid Prometheus metric name in `{line}`"
        )));
    }

    let metric_name = &line[..idx];

    while idx < bytes.len() && (bytes[idx] == b' ' || bytes[idx] == b'\t') {
        idx += 1;
    }

    let mut labels = BTreeMap::new();
    if idx < bytes.len() && bytes[idx] == b'{' {
        let (parsed_labels, next_idx) = parse_labels_block(line, idx + 1, line_num)?;
        labels = parsed_labels;
        idx = next_idx;
    }

    let remainder = line[idx..].trim();
    if remainder.is_empty() {
        return Err(TelemetryError::InvalidPayload(format!(
            "line {line_num}: missing metric value for `{metric_name}`"
        )));
    }

    let mut tokens = remainder.split_whitespace();
    let value_token = tokens.next().ok_or_else(|| {
        TelemetryError::InvalidPayload(format!(
            "line {line_num}: missing metric value for `{metric_name}`"
        ))
    })?;

    let value = parse_prometheus_value(value_token, line_num)?;

    let recorded_at_utc = if let Some(ts_token) = tokens.next() {
        // Ignore OpenMetrics exemplar `# {trace_id="..."} ...` if present as timestamp token
        if ts_token == "#" {
            default_now.to_string()
        } else {
            parse_prometheus_timestamp(ts_token, line_num)?
        }
    } else {
        default_now.to_string()
    };

    let service_name = labels
        .get("service")
        .or_else(|| labels.get("service_name"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_service)
        .to_string();

    Ok(PrometheusRawSample {
        service_name,
        metric_name: metric_name.to_string(),
        labels,
        value,
        recorded_at_utc,
    })
}

fn is_metric_name_byte(b: u8, first: bool) -> bool {
    if first {
        b.is_ascii_alphabetic() || b == b'_' || b == b':'
    } else {
        b.is_ascii_alphanumeric() || b == b'_' || b == b':'
    }
}

fn is_label_name_byte(b: u8, first: bool) -> bool {
    if first {
        b.is_ascii_alphabetic() || b == b'_'
    } else {
        b.is_ascii_alphanumeric() || b == b'_'
    }
}

fn parse_labels_block(
    line: &str,
    mut idx: usize,
    line_num: usize,
) -> Result<(BTreeMap<String, String>, usize), TelemetryError> {
    let bytes = line.as_bytes();
    let mut labels = BTreeMap::new();

    loop {
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx >= bytes.len() {
            return Err(TelemetryError::InvalidPayload(format!(
                "line {line_num}: unterminated `{{` in Prometheus labels"
            )));
        }
        if bytes[idx] == b'}' {
            return Ok((labels, idx + 1));
        }

        let name_start = idx;
        while idx < bytes.len() && is_label_name_byte(bytes[idx], idx == name_start) {
            idx += 1;
        }
        if idx == name_start {
            return Err(TelemetryError::InvalidPayload(format!(
                "line {line_num}: invalid label name near `{}`",
                &line[idx..]
            )));
        }
        let label_name = &line[name_start..idx];

        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx >= bytes.len() || bytes[idx] != b'=' {
            return Err(TelemetryError::InvalidPayload(format!(
                "line {line_num}: expected `=` after label `{label_name}`"
            )));
        }
        idx += 1;

        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx >= bytes.len() || bytes[idx] != b'"' {
            return Err(TelemetryError::InvalidPayload(format!(
                "line {line_num}: expected quoted string value for label `{label_name}`"
            )));
        }
        idx += 1;

        let mut val_buf = String::new();
        let rest_chars = line[idx..].char_indices();
        let mut closed_at: Option<usize> = None;
        let mut escaped = false;

        for (rel_pos, ch) in rest_chars {
            if escaped {
                match ch {
                    'n' => val_buf.push('\n'),
                    '"' => val_buf.push('"'),
                    '\\' => val_buf.push('\\'),
                    't' => val_buf.push('\t'),
                    other => {
                        val_buf.push('\\');
                        val_buf.push(other);
                    }
                }
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == '"' {
                closed_at = Some(idx + rel_pos + 1);
                break;
            }
            val_buf.push(ch);
        }

        let Some(after_quote) = closed_at else {
            return Err(TelemetryError::InvalidPayload(format!(
                "line {line_num}: unterminated quoted value for label `{label_name}`"
            )));
        };
        idx = after_quote;
        labels.insert(label_name.to_string(), val_buf);

        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx < bytes.len() && bytes[idx] == b',' {
            idx += 1;
            continue;
        }
        if idx < bytes.len() && bytes[idx] == b'}' {
            return Ok((labels, idx + 1));
        }

        return Err(TelemetryError::InvalidPayload(format!(
            "line {line_num}: expected `,` or `}}` after label `{label_name}`"
        )));
    }
}

fn parse_prometheus_value(
    token: &str,
    line_num: usize,
) -> Result<PrometheusValueKind, TelemetryError> {
    if token.eq_ignore_ascii_case("nan")
        || token.eq_ignore_ascii_case("+nan")
        || token.eq_ignore_ascii_case("-nan")
    {
        return Ok(PrometheusValueKind::NaN);
    }
    if token.eq_ignore_ascii_case("+inf")
        || token.eq_ignore_ascii_case("inf")
        || token.eq_ignore_ascii_case("+infinity")
        || token.eq_ignore_ascii_case("infinity")
    {
        return Ok(PrometheusValueKind::PosInf);
    }
    if token.eq_ignore_ascii_case("-inf") || token.eq_ignore_ascii_case("-infinity") {
        return Ok(PrometheusValueKind::NegInf);
    }

    let parsed = token.parse::<f64>().map_err(|e| {
        TelemetryError::InvalidPayload(format!(
            "line {line_num}: invalid Prometheus float `{token}`: {e}"
        ))
    })?;

    if parsed.is_nan() {
        Ok(PrometheusValueKind::NaN)
    } else if parsed.is_infinite() {
        if parsed.is_sign_positive() {
            Ok(PrometheusValueKind::PosInf)
        } else {
            Ok(PrometheusValueKind::NegInf)
        }
    } else {
        Ok(PrometheusValueKind::Finite(parsed))
    }
}

fn parse_prometheus_timestamp(token: &str, line_num: usize) -> Result<String, TelemetryError> {
    if let Ok(raw_int) = token.parse::<i64>() {
        let mag = raw_int.unsigned_abs();
        let dt = if mag >= 100_000_000_000_000_000 {
            DateTime::<Utc>::from_timestamp_nanos(raw_int)
        } else if mag >= 100_000_000_000_000 {
            DateTime::<Utc>::from_timestamp_micros(raw_int).ok_or_else(|| {
                TelemetryError::InvalidPayload(format!(
                    "line {line_num}: out-of-range microsecond timestamp `{token}`"
                ))
            })?
        } else if mag >= 100_000_000_000 {
            DateTime::<Utc>::from_timestamp_millis(raw_int).ok_or_else(|| {
                TelemetryError::InvalidPayload(format!(
                    "line {line_num}: out-of-range millisecond timestamp `{token}`"
                ))
            })?
        } else {
            DateTime::<Utc>::from_timestamp(raw_int, 0).ok_or_else(|| {
                TelemetryError::InvalidPayload(format!(
                    "line {line_num}: out-of-range second timestamp `{token}`"
                ))
            })?
        };
        return Ok(dt.to_rfc3339_opts(SecondsFormat::Millis, true));
    }

    if let Ok(secs_f64) = token.parse::<f64>() {
        if secs_f64.is_finite() {
            let millis = (secs_f64 * 1_000.0).round() as i64;
            if let Some(dt) = DateTime::<Utc>::from_timestamp_millis(millis) {
                return Ok(dt.to_rfc3339_opts(SecondsFormat::Millis, true));
            }
        }
    }

    Err(TelemetryError::InvalidPayload(format!(
        "line {line_num}: invalid Prometheus timestamp `{token}`"
    )))
}

fn validate_scrape_host_and_ip(
    host: &str,
    raw_url: &str,
) -> Result<Option<IpAddr>, TelemetryError> {
    let lower = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if lower.is_empty() {
        return Err(TelemetryError::InvalidUri {
            uri: raw_url.to_string(),
            reason: "empty host".to_string(),
        });
    }
    if matches!(
        lower.as_str(),
        "metadata"
            | "metadata.google.internal"
            | "metadata.goog"
            | "instance-data"
            | "instance-data.ec2.internal"
    ) {
        return Err(TelemetryError::InvalidUri {
            uri: raw_url.to_string(),
            reason: format!("SSRF protection blocked cloud metadata host `{host}`"),
        });
    }
    if let Ok(ip) = lower.parse::<IpAddr>() {
        validate_scrape_ip(ip, raw_url)?;
        return Ok(Some(ip));
    }
    Ok(None)
}

fn validate_scrape_ip(ip: IpAddr, raw_url: &str) -> Result<(), TelemetryError> {
    if ip.is_loopback() {
        return Ok(());
    }
    let blocked_reason = match ip {
        IpAddr::V4(v4) => blocked_ipv4_reason(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                if mapped.is_loopback() {
                    return Ok(());
                }
                blocked_ipv4_reason(mapped)
            } else {
                blocked_ipv6_reason(v6)
            }
        }
    };
    if let Some(reason) = blocked_reason {
        return Err(TelemetryError::InvalidUri {
            uri: raw_url.to_string(),
            reason: format!("SSRF protection blocked scrape target IP `{ip}` ({reason})"),
        });
    }
    Ok(())
}

fn blocked_ipv4_reason(v4: Ipv4Addr) -> Option<&'static str> {
    let octets = v4.octets();
    if v4.is_unspecified() || octets[0] == 0 {
        Some("unspecified/zero network")
    } else if v4.is_link_local() {
        // Covers 169.254.0.0/16 including cloud metadata 169.254.169.254 and ECS 169.254.170.2
        Some("link-local / cloud metadata range 169.254.0.0/16")
    } else if octets[0] == 100 && (octets[1] & 0b1100_0000) == 64 {
        // Covers 100.64.0.0/10 including Alibaba Cloud IMDS 100.100.100.200
        Some("shared address / cloud metadata range 100.64.0.0/10")
    } else if v4.is_multicast() || v4.is_broadcast() {
        Some("multicast or broadcast address")
    } else {
        None
    }
}

fn blocked_ipv6_reason(v6: Ipv6Addr) -> Option<&'static str> {
    let seg0 = v6.segments()[0];
    if v6.is_unspecified() {
        Some("unspecified IPv6 address")
    } else if (seg0 & 0xffc0) == 0xfe80 {
        Some("IPv6 link-local range fe80::/10")
    } else if (seg0 & 0xfe00) == 0xfc00 {
        // Covers fc00::/7 unique local addresses including AWS EC2 IPv6 IMDS fd00:ec2::254
        Some("IPv6 unique-local / EC2 metadata range fc00::/7")
    } else if v6.is_multicast() {
        Some("IPv6 multicast address")
    } else {
        None
    }
}

async fn fetch_http1_get(raw_url: &str) -> Result<Bytes, TelemetryError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(TelemetryError::InvalidUri {
            uri: raw_url.to_string(),
            reason: "URL must not be empty".to_string(),
        });
    }
    let normalized = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let uri: Uri =
        normalized
            .parse()
            .map_err(|e: http::uri::InvalidUri| TelemetryError::InvalidUri {
                uri: raw_url.to_string(),
                reason: e.to_string(),
            })?;

    let is_https = match uri.scheme_str() {
        Some("http") | None => false,
        Some("https") => true,
        Some(other) => {
            return Err(TelemetryError::InvalidUri {
                uri: raw_url.to_string(),
                reason: format!("unsupported URI scheme `{other}` (expected `http` or `https`)"),
            });
        }
    };

    let authority = uri
        .authority()
        .ok_or_else(|| TelemetryError::InvalidUri {
            uri: raw_url.to_string(),
            reason: "missing host authority".to_string(),
        })?
        .as_str()
        .to_string();

    let host_raw = uri.host().ok_or_else(|| TelemetryError::InvalidUri {
        uri: raw_url.to_string(),
        reason: "missing host".to_string(),
    })?;
    let connect_host = host_raw
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host_raw)
        .to_string();
    let literal_ip = validate_scrape_host_and_ip(&connect_host, raw_url)?;
    let port = uri.port_u16().unwrap_or(if is_https { 443 } else { 80 });
    let path_and_query = uri
        .path_and_query()
        .map(|pq| pq.as_str().to_string())
        .unwrap_or_else(|| "/metrics".to_string());

    let scrape_fut = async move {
        let resolved_addrs: Vec<SocketAddr> = if let Some(ip) = literal_ip {
            vec![SocketAddr::new(ip, port)]
        } else {
            let resolved: Vec<SocketAddr> = lookup_host((connect_host.as_str(), port))
                .await
                .map_err(|e| TelemetryError::Upstream {
                    target: raw_url.to_string(),
                    reason: e.to_string(),
                })?
                .collect();
            if resolved.is_empty() {
                return Err(TelemetryError::Upstream {
                    target: raw_url.to_string(),
                    reason: format!("DNS resolution returned no addresses for `{connect_host}`"),
                });
            }
            for addr in &resolved {
                validate_scrape_ip(addr.ip(), raw_url)?;
            }
            resolved
        };

        if is_https {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let mut client_builder = reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(PROMETHEUS_SCRAPE_TIMEOUT);
            if literal_ip.is_none() {
                client_builder = client_builder.resolve_to_addrs(&connect_host, &resolved_addrs);
            }
            let client = client_builder
                .build()
                .map_err(|e| TelemetryError::Upstream {
                    target: raw_url.to_string(),
                    reason: format!("failed building rustls HTTPS client: {e}"),
                })?;
            let target_url = format!("https://{authority}{path_and_query}");
            let mut resp = client
                .get(&target_url)
                .header(ACCEPT, "text/plain; version=0.0.4; charset=utf-8")
                .send()
                .await
                .map_err(|e| TelemetryError::Upstream {
                    target: raw_url.to_string(),
                    reason: e.to_string(),
                })?;

            let status = resp.status();
            if !status.is_success() {
                return Err(TelemetryError::Upstream {
                    target: raw_url.to_string(),
                    reason: format!("HTTP {}", status.as_u16()),
                });
            }

            if let Some(len) = resp.content_length() {
                if len > MAX_PROMETHEUS_SCRAPE_BYTES as u64 {
                    return Err(TelemetryError::InvalidPayload(format!(
                        "Prometheus endpoint exceeded {MAX_PROMETHEUS_SCRAPE_BYTES} byte limit"
                    )));
                }
            }

            let mut buf = Vec::new();
            while let Some(chunk) = resp.chunk().await.map_err(|e| TelemetryError::Upstream {
                target: raw_url.to_string(),
                reason: e.to_string(),
            })? {
                if buf.len().saturating_add(chunk.len()) > MAX_PROMETHEUS_SCRAPE_BYTES {
                    return Err(TelemetryError::InvalidPayload(format!(
                        "Prometheus endpoint exceeded {MAX_PROMETHEUS_SCRAPE_BYTES} byte limit"
                    )));
                }
                buf.extend_from_slice(&chunk);
            }
            return Ok(Bytes::from(buf));
        }

        let target_addr = resolved_addrs[0];

        let stream =
            TcpStream::connect(target_addr)
                .await
                .map_err(|e| TelemetryError::Upstream {
                    target: raw_url.to_string(),
                    reason: e.to_string(),
                })?;
        let _ = stream.set_nodelay(true);

        let io = TokioIo::new(stream);
        let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
            .await
            .map_err(|e| TelemetryError::Upstream {
                target: raw_url.to_string(),
                reason: e.to_string(),
            })?;

        tokio::spawn(async move {
            let _ = conn.await;
        });

        let req = Request::builder()
            .method(Method::GET)
            .uri(&path_and_query)
            .header(HOST, &authority)
            .header(ACCEPT, "text/plain; version=0.0.4; charset=utf-8")
            .header(CONNECTION, "close")
            .body(Full::new(Bytes::new()))?;

        let resp = sender
            .send_request(req)
            .await
            .map_err(|e| TelemetryError::Upstream {
                target: raw_url.to_string(),
                reason: e.to_string(),
            })?;

        let status = resp.status();
        if !status.is_success() {
            return Err(TelemetryError::Upstream {
                target: raw_url.to_string(),
                reason: format!("HTTP {}", status.as_u16()),
            });
        }

        let body = Limited::new(resp.into_body(), MAX_PROMETHEUS_SCRAPE_BYTES)
            .collect()
            .await
            .map_err(|err| {
                if err.downcast_ref::<LengthLimitError>().is_some() {
                    TelemetryError::InvalidPayload(format!(
                        "Prometheus endpoint exceeded {MAX_PROMETHEUS_SCRAPE_BYTES} byte limit"
                    ))
                } else {
                    TelemetryError::Upstream {
                        target: raw_url.to_string(),
                        reason: err.to_string(),
                    }
                }
            })?
            .to_bytes();

        Ok(body)
    };

    tokio::time::timeout(PROMETHEUS_SCRAPE_TIMEOUT, scrape_fut)
        .await
        .map_err(|_| TelemetryError::Upstream {
            target: raw_url.to_string(),
            reason: format!(
                "Prometheus scrape timed out after {}s",
                PROMETHEUS_SCRAPE_TIMEOUT.as_secs()
            ),
        })?
}
