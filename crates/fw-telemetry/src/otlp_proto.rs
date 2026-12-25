//! Binary OpenTelemetry Protocol (OTLP) Protobuf decoders (`prost` + `opentelemetry-proto`),
//! bounded `gzip` / `zstd` decompression (`MAX_OTLP_DECOMPRESSED_BYTES` = 32 MiB), and
//! 5-byte gRPC message framing (`[compressed_flag: u8, msg_len: u32 BE]`).

use std::collections::BTreeMap;
use std::io::Read;

use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use chrono::{DateTime, SecondsFormat, Utc};
use flate2::read::GzDecoder;
use fw_protocol::now_utc_rfc3339;
use opentelemetry_proto::tonic::collector::logs::v1::{
    ExportLogsServiceRequest, ExportLogsServiceResponse,
};
use opentelemetry_proto::tonic::collector::metrics::v1::{
    ExportMetricsServiceRequest, ExportMetricsServiceResponse,
};
use opentelemetry_proto::tonic::collector::trace::v1::{
    ExportTraceServiceRequest, ExportTraceServiceResponse,
};
use opentelemetry_proto::tonic::common::v1::{any_value, AnyValue, KeyValue};
use opentelemetry_proto::tonic::metrics::v1::{metric, number_data_point, NumberDataPoint};
use opentelemetry_proto::tonic::resource::v1::Resource;
use prost::Message;
use serde_json::{Map, Value};

use crate::store::{LogRecord, MetricSample, SpanRecord};
use crate::TelemetryError;

/// Strict upper bound on decompressed OTLP HTTP/gRPC payloads (32 MiB) to defeat zip/zstd bombs.
pub const MAX_OTLP_DECOMPRESSED_BYTES: usize = 32 * 1024 * 1024;

/// Maximum decoded spans, metric samples, or log records permitted per OTLP request.
pub const MAX_OTLP_RECORDS_PER_REQUEST: usize = 50_000;

/// Maximum cumulative decoded attribute / label entries permitted across all records in one OTLP request
/// to prevent quadratic RAM amplification when cloning resource/scope attributes.
pub const MAX_OTLP_ATTRIBUTES_PER_REQUEST: usize = 100_000;

/// Maximum explicit histogram buckets or summary quantiles permitted per data point.
pub const MAX_OTLP_HISTOGRAM_BUCKETS: usize = 1_024;

/// gRPC-framed OTLP collector service route for traces.
pub const GRPC_TRACE_EXPORT_PATH: &str =
    "/opentelemetry.proto.collector.trace.v1.TraceService/Export";
/// gRPC-framed OTLP collector service route for metrics.
pub const GRPC_METRICS_EXPORT_PATH: &str =
    "/opentelemetry.proto.collector.metrics.v1.MetricsService/Export";
/// gRPC-framed OTLP collector service route for logs.
pub const GRPC_LOGS_EXPORT_PATH: &str = "/opentelemetry.proto.collector.logs.v1.LogsService/Export";

/// Decompresses `raw` according to `content_encoding` (`identity`, `gzip`, `x-gzip`, `zstd`),
/// enforcing [`MAX_OTLP_DECOMPRESSED_BYTES`] via [`std::io::Read::take`] so decompression bombs
/// immediately fail with [`TelemetryError::PayloadTooLarge`] (`413 Payload Too Large`) without OOM.
pub fn decompress_otlp_body(
    raw: &[u8],
    content_encoding: Option<&str>,
) -> Result<Vec<u8>, TelemetryError> {
    decompress_bounded_with_limit(raw, content_encoding, MAX_OTLP_DECOMPRESSED_BYTES)
}

fn decompress_bounded_with_limit(
    raw: &[u8],
    content_encoding: Option<&str>,
    max_bytes: usize,
) -> Result<Vec<u8>, TelemetryError> {
    let enc = content_encoding
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("identity");

    if enc.eq_ignore_ascii_case("identity") {
        if raw.len() > max_bytes {
            return Err(TelemetryError::PayloadTooLarge(format!(
                "OTLP payload size {} exceeds {} byte limit",
                raw.len(),
                MAX_OTLP_DECOMPRESSED_BYTES
            )));
        }
        return Ok(raw.to_vec());
    }

    let cap_plus_one = (max_bytes as u64).saturating_add(1);

    if enc.eq_ignore_ascii_case("gzip") || enc.eq_ignore_ascii_case("x-gzip") {
        let decoder = GzDecoder::new(raw);
        return read_bounded(decoder, max_bytes, cap_plus_one, "gzip");
    }

    if enc.eq_ignore_ascii_case("zstd") {
        let decoder = zstd::stream::read::Decoder::new(raw).map_err(|e| {
            TelemetryError::InvalidPayload(format!("invalid zstd stream header: {e}"))
        })?;
        return read_bounded(decoder, max_bytes, cap_plus_one, "zstd");
    }

    Err(TelemetryError::InvalidPayload(format!(
        "unsupported Content-Encoding `{enc}` (expected `identity`, `gzip`, or `zstd`)"
    )))
}

fn read_bounded<R: Read>(
    reader: R,
    max_bytes: usize,
    cap_plus_one: u64,
    codec_name: &str,
) -> Result<Vec<u8>, TelemetryError> {
    let mut limited = reader.take(cap_plus_one);
    let mut out = Vec::with_capacity(max_bytes.min(64 * 1024));
    limited.read_to_end(&mut out).map_err(|e| {
        TelemetryError::InvalidPayload(format!("corrupt {codec_name} compressed OTLP body: {e}"))
    })?;
    if out.len() > max_bytes {
        return Err(TelemetryError::PayloadTooLarge(format!(
            "decompressed {codec_name} OTLP payload exceeds {} byte limit",
            MAX_OTLP_DECOMPRESSED_BYTES
        )));
    }
    Ok(out)
}

/// Wraps an encoded Protobuf message in a 5-byte uncompressed gRPC frame
/// (`[compressed_flag = 0u8, msg_len: u32 BE]`).
pub fn encode_grpc_frame(protobuf_bytes: &[u8]) -> Result<Vec<u8>, TelemetryError> {
    let len_u32 = u32::try_from(protobuf_bytes.len()).map_err(|_| {
        TelemetryError::PayloadTooLarge("gRPC response exceeds u32 frame limit".to_string())
    })?;
    let mut framed = Vec::with_capacity(5 + protobuf_bytes.len());
    framed.push(0u8);
    framed.extend_from_slice(&len_u32.to_be_bytes());
    framed.extend_from_slice(protobuf_bytes);
    Ok(framed)
}

/// Unframes one or more 5-byte gRPC messages (`[compressed_flag: u8, msg_len: u32 BE]`),
/// decompressing compressed frames (`compressed_flag == 1`) with `grpc_encoding` (or magic-byte
/// detection for `gzip` / `zstd`) under a cumulative [`MAX_OTLP_DECOMPRESSED_BYTES`] budget.
pub fn decode_grpc_frames(
    framed: &[u8],
    grpc_encoding: Option<&str>,
) -> Result<Vec<Vec<u8>>, TelemetryError> {
    if framed.is_empty() {
        return Err(TelemetryError::InvalidPayload(
            "empty gRPC request body (missing 5-byte frame header)".to_string(),
        ));
    }

    let mut offset = 0usize;
    let mut total_decompressed = 0usize;
    let mut messages = Vec::new();

    while offset < framed.len() {
        if framed.len() - offset < 5 {
            return Err(TelemetryError::InvalidPayload(
                "truncated 5-byte gRPC message header".to_string(),
            ));
        }
        let compressed_flag = framed[offset];
        let msg_len = u32::from_be_bytes([
            framed[offset + 1],
            framed[offset + 2],
            framed[offset + 3],
            framed[offset + 4],
        ]) as usize;
        offset += 5;

        if framed.len() - offset < msg_len {
            return Err(TelemetryError::InvalidPayload(format!(
                "truncated gRPC frame payload: expected {msg_len} bytes, got {}",
                framed.len() - offset
            )));
        }
        let raw_msg = &framed[offset..offset + msg_len];
        offset += msg_len;

        let remaining_budget = MAX_OTLP_DECOMPRESSED_BYTES
            .checked_sub(total_decompressed)
            .ok_or_else(|| {
                TelemetryError::PayloadTooLarge(format!(
                    "gRPC payload exceeds {} byte limit",
                    MAX_OTLP_DECOMPRESSED_BYTES
                ))
            })?;

        let decoded_msg = match compressed_flag {
            0 => {
                if raw_msg.len() > remaining_budget {
                    return Err(TelemetryError::PayloadTooLarge(format!(
                        "gRPC frame length {} exceeds {} byte limit",
                        raw_msg.len(),
                        MAX_OTLP_DECOMPRESSED_BYTES
                    )));
                }
                raw_msg.to_vec()
            }
            1 => {
                let effective_encoding = grpc_encoding
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("identity"))
                    .or_else(|| sniff_compression_magic(raw_msg))
                    .ok_or_else(|| {
                        TelemetryError::InvalidPayload(
                            "gRPC compressed_flag=1 set without `grpc-encoding` header".to_string(),
                        )
                    })?;
                decompress_bounded_with_limit(raw_msg, Some(effective_encoding), remaining_budget)?
            }
            other => {
                return Err(TelemetryError::InvalidPayload(format!(
                    "invalid gRPC compressed_flag `{other}` (expected 0 or 1)"
                )));
            }
        };

        total_decompressed = total_decompressed.saturating_add(decoded_msg.len());
        messages.push(decoded_msg);
    }

    Ok(messages)
}

fn sniff_compression_magic(raw: &[u8]) -> Option<&'static str> {
    if raw.len() >= 2 && raw[0] == 0x1f && raw[1] == 0x8b {
        Some("gzip")
    } else if raw.len() >= 4 && raw[0] == 0x28 && raw[1] == 0xb5 && raw[2] == 0x2f && raw[3] == 0xfd
    {
        Some("zstd")
    } else {
        None
    }
}

/// Encodes an empty successful `ExportTraceServiceResponse` as Protobuf bytes.
pub fn encode_trace_export_response() -> Vec<u8> {
    ExportTraceServiceResponse {
        partial_success: None,
    }
    .encode_to_vec()
}

/// Encodes an empty successful `ExportMetricsServiceResponse` as Protobuf bytes.
pub fn encode_metrics_export_response() -> Vec<u8> {
    ExportMetricsServiceResponse {
        partial_success: None,
    }
    .encode_to_vec()
}

/// Encodes an empty successful `ExportLogsServiceResponse` as Protobuf bytes.
pub fn encode_logs_export_response() -> Vec<u8> {
    ExportLogsServiceResponse {
        partial_success: None,
    }
    .encode_to_vec()
}

/// Decodes a binary Protobuf `ExportTraceServiceRequest` into normalized [`SpanRecord`]s.
pub fn decode_otlp_traces_proto(raw: &[u8]) -> Result<Vec<SpanRecord>, TelemetryError> {
    let req = ExportTraceServiceRequest::decode(raw).map_err(|e| {
        TelemetryError::InvalidPayload(format!(
            "failed to decode ExportTraceServiceRequest protobuf: {e}"
        ))
    })?;
    convert_trace_export_request(&req)
}

/// Converts a parsed [`ExportTraceServiceRequest`] into normalized [`SpanRecord`]s.
pub fn convert_trace_export_request(
    req: &ExportTraceServiceRequest,
) -> Result<Vec<SpanRecord>, TelemetryError> {
    let now_default = now_utc_rfc3339();
    let mut out = Vec::new();
    let mut total_attrs = 0usize;

    for rs in &req.resource_spans {
        let resource_attrs = extract_proto_resource_attrs(rs.resource.as_ref());
        let service_name = resolve_service_name(&resource_attrs, None);

        for scope_spans in &rs.scope_spans {
            let scope_attrs = scope_spans
                .scope
                .as_ref()
                .map(|sc| convert_proto_kv_slice(&sc.attributes))
                .unwrap_or_default();

            for span in &scope_spans.spans {
                if out.len() >= MAX_OTLP_RECORDS_PER_REQUEST {
                    return Err(TelemetryError::PayloadTooLarge(format!(
                        "OTLP trace request exceeds maximum of {MAX_OTLP_RECORDS_PER_REQUEST} spans"
                    )));
                }
                if span.trace_id.is_empty() || span.span_id.is_empty() {
                    return Err(TelemetryError::InvalidPayload(
                        "OTLP protobuf span missing `trace_id` or `span_id`".to_string(),
                    ));
                }
                let trace_id = hex::encode(&span.trace_id);
                let span_id = hex::encode(&span.span_id);

                let operation_name = {
                    let trimmed = span.name.trim();
                    if trimmed.is_empty() {
                        "span".to_string()
                    } else {
                        trimmed.to_string()
                    }
                };

                // Pre-check attribute budget before cloning resource/scope maps to defeat quadratic amplification.
                let min_attrs = resource_attrs.len().max(scope_attrs.len());
                if total_attrs.saturating_add(min_attrs) > MAX_OTLP_ATTRIBUTES_PER_REQUEST {
                    return Err(TelemetryError::PayloadTooLarge(format!(
                        "OTLP trace request exceeds maximum of {MAX_OTLP_ATTRIBUTES_PER_REQUEST} total attributes"
                    )));
                }

                let mut attributes = resource_attrs.clone();
                for (k, v) in &scope_attrs {
                    attributes.insert(k.clone(), v.clone());
                }
                for (k, v) in convert_proto_kv_slice(&span.attributes) {
                    attributes.insert(k, v);
                }
                if !span.parent_span_id.is_empty() && !span.parent_span_id.iter().all(|&b| b == 0) {
                    attributes
                        .entry("parent_span_id".to_string())
                        .or_insert_with(|| hex::encode(&span.parent_span_id));
                }
                let kind_str = match span.kind {
                    1 => Some("INTERNAL"),
                    2 => Some("SERVER"),
                    3 => Some("CLIENT"),
                    4 => Some("PRODUCER"),
                    5 => Some("CONSUMER"),
                    _ => None,
                };
                if let Some(ks) = kind_str {
                    attributes
                        .entry("otel.span_kind".to_string())
                        .or_insert_with(|| ks.to_string());
                }
                if let Some(st) = span.status.as_ref() {
                    let msg = st.message.trim();
                    if !msg.is_empty() {
                        attributes
                            .entry("otel.status_description".to_string())
                            .or_insert_with(|| msg.to_string());
                    }
                }
                if !span.events.is_empty() {
                    attributes
                        .entry("otel.events_count".to_string())
                        .or_insert_with(|| span.events.len().to_string());
                    for ev in &span.events {
                        let ev_attrs = convert_proto_kv_slice(&ev.attributes);
                        if let Some(exc_msg) = ev_attrs.get("exception.message") {
                            attributes
                                .entry("error.message".to_string())
                                .or_insert_with(|| exc_msg.clone());
                        }
                        if ev.name == "gen_ai.evaluation.result"
                            || ev_attrs.contains_key("gen_ai.evaluation.name")
                        {
                            if let Some(name) = ev_attrs.get("gen_ai.evaluation.name") {
                                if let Some(score) = ev_attrs
                                    .get("gen_ai.evaluation.score.value")
                                    .or_else(|| ev_attrs.get("gen_ai.evaluation.score.label"))
                                {
                                    attributes.insert(
                                        format!("gen_ai.eval.{}", name.trim()),
                                        score.clone(),
                                    );
                                }
                            }
                        }
                        if ev.name.to_ascii_lowercase().contains("guardrail")
                            || ev_attrs
                                .get("guardrail.triggered")
                                .is_some_and(|v| v == "true" || v == "1")
                        {
                            attributes
                                .insert("guardrail.triggered".to_string(), "true".to_string());
                        }
                    }
                }
                if span.start_time_unix_nano > 0 {
                    attributes
                        .entry("otel.start_epoch_ms".to_string())
                        .or_insert_with(|| (span.start_time_unix_nano / 1_000_000).to_string());
                }
                total_attrs = total_attrs.saturating_add(attributes.len());
                if total_attrs > MAX_OTLP_ATTRIBUTES_PER_REQUEST {
                    return Err(TelemetryError::PayloadTooLarge(format!(
                        "OTLP trace request exceeds maximum of {MAX_OTLP_ATTRIBUTES_PER_REQUEST} total attributes"
                    )));
                }

                let http_route = attributes
                    .get("http.route")
                    .or_else(|| attributes.get("url.path"))
                    .or_else(|| attributes.get("http.target"))
                    .cloned();

                let status_code = attributes
                    .get("http.response.status_code")
                    .or_else(|| attributes.get("http.status_code"))
                    .and_then(|s| s.trim().parse::<u16>().ok())
                    .unwrap_or(0);

                let duration_ms = if span.end_time_unix_nano >= span.start_time_unix_nano
                    && span.end_time_unix_nano > 0
                {
                    ((span.end_time_unix_nano - span.start_time_unix_nano) as f64) / 1_000_000.0
                } else {
                    0.0
                };

                let otlp_status_err = span.status.as_ref().is_some_and(|st| st.code == 2);
                let is_error = otlp_status_err || status_code >= 500;

                let recorded_at_utc = non_zero_nanos_to_rfc3339(span.end_time_unix_nano)
                    .or_else(|| non_zero_nanos_to_rfc3339(span.start_time_unix_nano))
                    .unwrap_or_else(|| now_default.clone());

                out.push(SpanRecord {
                    trace_id,
                    span_id,
                    service_name: service_name.clone(),
                    operation_name,
                    http_route,
                    status_code,
                    duration_ms,
                    is_error,
                    attributes,
                    recorded_at_utc,
                });
            }
        }
    }

    Ok(out)
}

/// Decodes a binary Protobuf `ExportMetricsServiceRequest` into normalized [`MetricSample`]s,
/// supporting `Gauge`, `Sum`, `Histogram`, and `Summary` data points while merging resource and
/// data-point attributes.
pub fn decode_otlp_metrics_proto(raw: &[u8]) -> Result<Vec<MetricSample>, TelemetryError> {
    let req = ExportMetricsServiceRequest::decode(raw).map_err(|e| {
        TelemetryError::InvalidPayload(format!(
            "failed to decode ExportMetricsServiceRequest protobuf: {e}"
        ))
    })?;
    convert_metrics_export_request(&req)
}

fn push_bounded_metric_sample(
    out: &mut Vec<MetricSample>,
    total_attrs: &mut usize,
    sample: MetricSample,
) -> Result<(), TelemetryError> {
    if out.len() >= MAX_OTLP_RECORDS_PER_REQUEST {
        return Err(TelemetryError::PayloadTooLarge(format!(
            "OTLP metrics request exceeds maximum of {MAX_OTLP_RECORDS_PER_REQUEST} metric samples"
        )));
    }
    *total_attrs = total_attrs.saturating_add(sample.labels.len());
    if *total_attrs > MAX_OTLP_ATTRIBUTES_PER_REQUEST {
        return Err(TelemetryError::PayloadTooLarge(format!(
            "OTLP metrics request exceeds maximum of {MAX_OTLP_ATTRIBUTES_PER_REQUEST} total attributes"
        )));
    }
    out.push(sample);
    Ok(())
}

/// Converts a parsed [`ExportMetricsServiceRequest`] into normalized [`MetricSample`]s.
pub fn convert_metrics_export_request(
    req: &ExportMetricsServiceRequest,
) -> Result<Vec<MetricSample>, TelemetryError> {
    let now_default = now_utc_rfc3339();
    let mut out = Vec::new();
    let mut total_attrs = 0usize;

    for rm in &req.resource_metrics {
        let resource_attrs = extract_proto_resource_attrs(rm.resource.as_ref());

        for scope_metrics in &rm.scope_metrics {
            let scope_attrs = scope_metrics
                .scope
                .as_ref()
                .map(|sc| convert_proto_kv_slice(&sc.attributes))
                .unwrap_or_default();

            for m in &scope_metrics.metrics {
                let metric_name = m.name.trim();
                if metric_name.is_empty() {
                    continue;
                }

                let Some(ref data) = m.data else {
                    continue;
                };

                match data {
                    metric::Data::Gauge(gauge) => {
                        append_number_data_points(
                            &mut out,
                            &mut total_attrs,
                            metric_name,
                            &resource_attrs,
                            &scope_attrs,
                            &gauge.data_points,
                            &now_default,
                        )?;
                    }
                    metric::Data::Sum(sum) => {
                        append_number_data_points(
                            &mut out,
                            &mut total_attrs,
                            metric_name,
                            &resource_attrs,
                            &scope_attrs,
                            &sum.data_points,
                            &now_default,
                        )?;
                    }
                    metric::Data::Histogram(hist) => {
                        let base_name = metric_name.strip_suffix("_bucket").unwrap_or(metric_name);
                        let bucket_metric = format!("{base_name}_bucket");
                        let count_metric = format!("{base_name}_count");
                        let sum_metric = format!("{base_name}_sum");

                        for dp in &hist.data_points {
                            if dp.explicit_bounds.len() > MAX_OTLP_HISTOGRAM_BUCKETS
                                || dp.bucket_counts.len() > MAX_OTLP_HISTOGRAM_BUCKETS + 1
                            {
                                return Err(TelemetryError::PayloadTooLarge(format!(
                                    "OTLP histogram data point exceeds maximum of {MAX_OTLP_HISTOGRAM_BUCKETS} buckets"
                                )));
                            }
                            let min_attrs = resource_attrs.len().max(scope_attrs.len());
                            if total_attrs.saturating_add(min_attrs)
                                > MAX_OTLP_ATTRIBUTES_PER_REQUEST
                            {
                                return Err(TelemetryError::PayloadTooLarge(format!(
                                    "OTLP metrics request exceeds maximum of {MAX_OTLP_ATTRIBUTES_PER_REQUEST} total attributes"
                                )));
                            }

                            let dp_attrs = convert_proto_kv_slice(&dp.attributes);
                            let service_name =
                                resolve_service_name(&resource_attrs, Some(&dp_attrs));
                            let base_labels =
                                merge_metric_labels(&resource_attrs, &scope_attrs, &dp_attrs);
                            let recorded_at_utc = non_zero_nanos_to_rfc3339(dp.time_unix_nano)
                                .or_else(|| non_zero_nanos_to_rfc3339(dp.start_time_unix_nano))
                                .unwrap_or_else(|| now_default.clone());

                            if !dp.bucket_counts.is_empty() {
                                let mut cumulative_count: u64 = 0;
                                for (idx, &bound) in dp.explicit_bounds.iter().enumerate() {
                                    let delta = dp.bucket_counts.get(idx).copied().unwrap_or(0);
                                    cumulative_count = cumulative_count.saturating_add(delta);

                                    let mut bucket_labels = base_labels.clone();
                                    bucket_labels.insert("le".to_string(), format_le_bound(bound));
                                    push_bounded_metric_sample(
                                        &mut out,
                                        &mut total_attrs,
                                        MetricSample {
                                            service_name: service_name.clone(),
                                            metric_name: bucket_metric.clone(),
                                            labels: bucket_labels,
                                            value: cumulative_count as f64,
                                            recorded_at_utc: recorded_at_utc.clone(),
                                        },
                                    )?;
                                }

                                let inf_delta = dp
                                    .bucket_counts
                                    .get(dp.explicit_bounds.len())
                                    .copied()
                                    .unwrap_or(0);
                                cumulative_count =
                                    cumulative_count.saturating_add(inf_delta).max(dp.count);

                                let mut inf_labels = base_labels.clone();
                                inf_labels.insert("le".to_string(), "+Inf".to_string());
                                push_bounded_metric_sample(
                                    &mut out,
                                    &mut total_attrs,
                                    MetricSample {
                                        service_name: service_name.clone(),
                                        metric_name: bucket_metric.clone(),
                                        labels: inf_labels,
                                        value: cumulative_count as f64,
                                        recorded_at_utc: recorded_at_utc.clone(),
                                    },
                                )?;
                            }

                            push_bounded_metric_sample(
                                &mut out,
                                &mut total_attrs,
                                MetricSample {
                                    service_name: service_name.clone(),
                                    metric_name: count_metric.clone(),
                                    labels: base_labels.clone(),
                                    value: dp.count as f64,
                                    recorded_at_utc: recorded_at_utc.clone(),
                                },
                            )?;

                            if let Some(sum_val) = dp.sum {
                                if sum_val.is_finite() {
                                    push_bounded_metric_sample(
                                        &mut out,
                                        &mut total_attrs,
                                        MetricSample {
                                            service_name,
                                            metric_name: sum_metric.clone(),
                                            labels: base_labels,
                                            value: sum_val,
                                            recorded_at_utc,
                                        },
                                    )?;
                                }
                            }
                        }
                    }
                    metric::Data::Summary(summary) => {
                        let count_metric = format!("{metric_name}_count");
                        let sum_metric = format!("{metric_name}_sum");
                        for dp in &summary.data_points {
                            if dp.quantile_values.len() > MAX_OTLP_HISTOGRAM_BUCKETS {
                                return Err(TelemetryError::PayloadTooLarge(format!(
                                    "OTLP summary data point exceeds maximum of {MAX_OTLP_HISTOGRAM_BUCKETS} quantiles"
                                )));
                            }
                            let min_attrs = resource_attrs.len().max(scope_attrs.len());
                            if total_attrs.saturating_add(min_attrs)
                                > MAX_OTLP_ATTRIBUTES_PER_REQUEST
                            {
                                return Err(TelemetryError::PayloadTooLarge(format!(
                                    "OTLP metrics request exceeds maximum of {MAX_OTLP_ATTRIBUTES_PER_REQUEST} total attributes"
                                )));
                            }

                            let dp_attrs = convert_proto_kv_slice(&dp.attributes);
                            let service_name =
                                resolve_service_name(&resource_attrs, Some(&dp_attrs));
                            let base_labels =
                                merge_metric_labels(&resource_attrs, &scope_attrs, &dp_attrs);
                            let recorded_at_utc = non_zero_nanos_to_rfc3339(dp.time_unix_nano)
                                .or_else(|| non_zero_nanos_to_rfc3339(dp.start_time_unix_nano))
                                .unwrap_or_else(|| now_default.clone());

                            for qv in &dp.quantile_values {
                                if !qv.value.is_finite() {
                                    continue;
                                }
                                let mut q_labels = base_labels.clone();
                                q_labels
                                    .insert("quantile".to_string(), format_le_bound(qv.quantile));
                                push_bounded_metric_sample(
                                    &mut out,
                                    &mut total_attrs,
                                    MetricSample {
                                        service_name: service_name.clone(),
                                        metric_name: metric_name.to_string(),
                                        labels: q_labels,
                                        value: qv.value,
                                        recorded_at_utc: recorded_at_utc.clone(),
                                    },
                                )?;
                            }

                            push_bounded_metric_sample(
                                &mut out,
                                &mut total_attrs,
                                MetricSample {
                                    service_name: service_name.clone(),
                                    metric_name: count_metric.clone(),
                                    labels: base_labels.clone(),
                                    value: dp.count as f64,
                                    recorded_at_utc: recorded_at_utc.clone(),
                                },
                            )?;

                            if dp.sum.is_finite() {
                                push_bounded_metric_sample(
                                    &mut out,
                                    &mut total_attrs,
                                    MetricSample {
                                        service_name,
                                        metric_name: sum_metric.clone(),
                                        labels: base_labels,
                                        value: dp.sum,
                                        recorded_at_utc,
                                    },
                                )?;
                            }
                        }
                    }
                    metric::Data::ExponentialHistogram(exp_hist) => {
                        let count_metric = format!("{metric_name}_count");
                        let sum_metric = format!("{metric_name}_sum");
                        for dp in &exp_hist.data_points {
                            let pos_buckets = dp
                                .positive
                                .as_ref()
                                .map(|b| b.bucket_counts.len())
                                .unwrap_or(0);
                            let neg_buckets = dp
                                .negative
                                .as_ref()
                                .map(|b| b.bucket_counts.len())
                                .unwrap_or(0);
                            if pos_buckets > MAX_OTLP_HISTOGRAM_BUCKETS
                                || neg_buckets > MAX_OTLP_HISTOGRAM_BUCKETS
                            {
                                return Err(TelemetryError::PayloadTooLarge(format!(
                                    "OTLP exponential histogram exceeds maximum of {MAX_OTLP_HISTOGRAM_BUCKETS} buckets"
                                )));
                            }
                            let min_attrs = resource_attrs.len().max(scope_attrs.len());
                            if total_attrs.saturating_add(min_attrs)
                                > MAX_OTLP_ATTRIBUTES_PER_REQUEST
                            {
                                return Err(TelemetryError::PayloadTooLarge(format!(
                                    "OTLP metrics request exceeds maximum of {MAX_OTLP_ATTRIBUTES_PER_REQUEST} total attributes"
                                )));
                            }

                            let dp_attrs = convert_proto_kv_slice(&dp.attributes);
                            let service_name =
                                resolve_service_name(&resource_attrs, Some(&dp_attrs));
                            let base_labels =
                                merge_metric_labels(&resource_attrs, &scope_attrs, &dp_attrs);
                            let recorded_at_utc = non_zero_nanos_to_rfc3339(dp.time_unix_nano)
                                .or_else(|| non_zero_nanos_to_rfc3339(dp.start_time_unix_nano))
                                .unwrap_or_else(|| now_default.clone());

                            push_bounded_metric_sample(
                                &mut out,
                                &mut total_attrs,
                                MetricSample {
                                    service_name: service_name.clone(),
                                    metric_name: count_metric.clone(),
                                    labels: base_labels.clone(),
                                    value: dp.count as f64,
                                    recorded_at_utc: recorded_at_utc.clone(),
                                },
                            )?;

                            if let Some(sum_val) = dp.sum {
                                if sum_val.is_finite() {
                                    push_bounded_metric_sample(
                                        &mut out,
                                        &mut total_attrs,
                                        MetricSample {
                                            service_name,
                                            metric_name: sum_metric.clone(),
                                            labels: base_labels,
                                            value: sum_val,
                                            recorded_at_utc,
                                        },
                                    )?;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(out)
}

fn append_number_data_points(
    out: &mut Vec<MetricSample>,
    total_attrs: &mut usize,
    metric_name: &str,
    resource_attrs: &BTreeMap<String, String>,
    scope_attrs: &BTreeMap<String, String>,
    data_points: &[NumberDataPoint],
    now_default: &str,
) -> Result<(), TelemetryError> {
    for dp in data_points {
        let Some(ref raw_val) = dp.value else {
            continue;
        };
        let value = match raw_val {
            number_data_point::Value::AsDouble(d) => *d,
            number_data_point::Value::AsInt(i) => *i as f64,
        };
        if !value.is_finite() {
            continue;
        }
        let min_attrs = resource_attrs.len().max(scope_attrs.len());
        if total_attrs.saturating_add(min_attrs) > MAX_OTLP_ATTRIBUTES_PER_REQUEST {
            return Err(TelemetryError::PayloadTooLarge(format!(
                "OTLP metrics request exceeds maximum of {MAX_OTLP_ATTRIBUTES_PER_REQUEST} total attributes"
            )));
        }

        let dp_attrs = convert_proto_kv_slice(&dp.attributes);
        let service_name = resolve_service_name(resource_attrs, Some(&dp_attrs));
        let labels = merge_metric_labels(resource_attrs, scope_attrs, &dp_attrs);
        let recorded_at_utc = non_zero_nanos_to_rfc3339(dp.time_unix_nano)
            .or_else(|| non_zero_nanos_to_rfc3339(dp.start_time_unix_nano))
            .unwrap_or_else(|| now_default.to_string());

        push_bounded_metric_sample(
            out,
            total_attrs,
            MetricSample {
                service_name,
                metric_name: metric_name.to_string(),
                labels,
                value,
                recorded_at_utc,
            },
        )?;
    }
    Ok(())
}

/// Decodes a binary Protobuf `ExportLogsServiceRequest` into normalized [`LogRecord`]s.
pub fn decode_otlp_logs_proto(raw: &[u8]) -> Result<Vec<LogRecord>, TelemetryError> {
    let req = ExportLogsServiceRequest::decode(raw).map_err(|e| {
        TelemetryError::InvalidPayload(format!(
            "failed to decode ExportLogsServiceRequest protobuf: {e}"
        ))
    })?;
    convert_logs_export_request(&req)
}

/// Converts a parsed [`ExportLogsServiceRequest`] into normalized [`LogRecord`]s.
pub fn convert_logs_export_request(
    req: &ExportLogsServiceRequest,
) -> Result<Vec<LogRecord>, TelemetryError> {
    let now_default = now_utc_rfc3339();
    let mut out = Vec::new();
    let mut total_attrs = 0usize;

    for rl in &req.resource_logs {
        let resource_attrs = extract_proto_resource_attrs(rl.resource.as_ref());
        let service_name = resolve_service_name(&resource_attrs, None);

        for scope_logs in &rl.scope_logs {
            let scope_attrs = scope_logs
                .scope
                .as_ref()
                .map(|sc| convert_proto_kv_slice(&sc.attributes))
                .unwrap_or_default();

            for rec in &scope_logs.log_records {
                if out.len() >= MAX_OTLP_RECORDS_PER_REQUEST {
                    return Err(TelemetryError::PayloadTooLarge(format!(
                        "OTLP logs request exceeds maximum of {MAX_OTLP_RECORDS_PER_REQUEST} log records"
                    )));
                }
                let severity_text = {
                    let trimmed = rec.severity_text.trim();
                    if !trimmed.is_empty() {
                        trimmed.to_string()
                    } else if rec.severity_number >= 21 {
                        "FATAL".to_string()
                    } else if rec.severity_number >= 17 {
                        "ERROR".to_string()
                    } else if rec.severity_number >= 13 {
                        "WARN".to_string()
                    } else if rec.severity_number >= 9 {
                        "INFO".to_string()
                    } else if rec.severity_number >= 5 {
                        "DEBUG".to_string()
                    } else if rec.severity_number >= 1 {
                        "TRACE".to_string()
                    } else {
                        "INFO".to_string()
                    }
                };

                let body = rec
                    .body
                    .as_ref()
                    .and_then(any_value_proto_to_string)
                    .unwrap_or_default();

                let trace_id = if rec.trace_id.is_empty() || rec.trace_id.iter().all(|&b| b == 0) {
                    None
                } else {
                    Some(hex::encode(&rec.trace_id))
                };

                let min_attrs = resource_attrs.len().max(scope_attrs.len());
                if total_attrs.saturating_add(min_attrs) > MAX_OTLP_ATTRIBUTES_PER_REQUEST {
                    return Err(TelemetryError::PayloadTooLarge(format!(
                        "OTLP logs request exceeds maximum of {MAX_OTLP_ATTRIBUTES_PER_REQUEST} total attributes"
                    )));
                }

                let mut attributes = resource_attrs.clone();
                for (k, v) in &scope_attrs {
                    attributes.insert(k.clone(), v.clone());
                }
                for (k, v) in convert_proto_kv_slice(&rec.attributes) {
                    attributes.insert(k, v);
                }
                total_attrs = total_attrs.saturating_add(attributes.len());
                if total_attrs > MAX_OTLP_ATTRIBUTES_PER_REQUEST {
                    return Err(TelemetryError::PayloadTooLarge(format!(
                        "OTLP logs request exceeds maximum of {MAX_OTLP_ATTRIBUTES_PER_REQUEST} total attributes"
                    )));
                }

                let recorded_at_utc = non_zero_nanos_to_rfc3339(rec.time_unix_nano)
                    .or_else(|| non_zero_nanos_to_rfc3339(rec.observed_time_unix_nano))
                    .unwrap_or_else(|| now_default.clone());

                out.push(LogRecord {
                    service_name: service_name.clone(),
                    severity_text,
                    body,
                    trace_id,
                    attributes,
                    recorded_at_utc,
                });
            }
        }
    }

    Ok(out)
}

fn extract_proto_resource_attrs(resource: Option<&Resource>) -> BTreeMap<String, String> {
    resource
        .map(|r| convert_proto_kv_slice(&r.attributes))
        .unwrap_or_default()
}

fn resolve_service_name(
    resource_attrs: &BTreeMap<String, String>,
    point_attrs: Option<&BTreeMap<String, String>>,
) -> String {
    resource_attrs
        .get("service.name")
        .or_else(|| resource_attrs.get("service_name"))
        .or_else(|| resource_attrs.get("service"))
        .or_else(|| {
            point_attrs.and_then(|pa| {
                pa.get("service")
                    .or_else(|| pa.get("service.name"))
                    .or_else(|| pa.get("service_name"))
            })
        })
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown-service")
        .to_string()
}

fn merge_metric_labels(
    resource_attrs: &BTreeMap<String, String>,
    scope_attrs: &BTreeMap<String, String>,
    dp_attrs: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut labels = BTreeMap::new();
    for (k, v) in resource_attrs {
        labels.insert(k.clone(), v.clone());
    }
    for (k, v) in scope_attrs {
        labels.insert(k.clone(), v.clone());
    }
    for (k, v) in dp_attrs {
        labels.insert(k.clone(), v.clone());
    }
    labels
}

fn convert_proto_kv_slice(kvs: &[KeyValue]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for kv in kvs {
        let key = kv.key.trim();
        if key.is_empty() {
            continue;
        }
        if let Some(val_str) = kv.value.as_ref().and_then(any_value_proto_to_string) {
            out.insert(key.to_string(), val_str);
        }
    }
    out
}

fn any_value_proto_to_string(any_val: &AnyValue) -> Option<String> {
    let inner = any_val.value.as_ref()?;
    match inner {
        any_value::Value::StringValue(s) => Some(s.clone()),
        any_value::Value::BoolValue(b) => Some(b.to_string()),
        any_value::Value::IntValue(i) => Some(i.to_string()),
        any_value::Value::DoubleValue(d) => Some(d.to_string()),
        any_value::Value::BytesValue(bytes) => Some(BASE64_STD.encode(bytes)),
        any_value::Value::ArrayValue(arr) => {
            let items: Vec<Value> = arr
                .values
                .iter()
                .filter_map(any_value_proto_to_json)
                .collect();
            Some(Value::Array(items).to_string())
        }
        any_value::Value::KvlistValue(kvl) => {
            let mut map = Map::new();
            for kv in &kvl.values {
                if let Some(v) = kv.value.as_ref().and_then(any_value_proto_to_json) {
                    map.insert(kv.key.clone(), v);
                }
            }
            Some(Value::Object(map).to_string())
        }
        any_value::Value::StringValueStrindex(_) => None,
    }
}

fn any_value_proto_to_json(any_val: &AnyValue) -> Option<Value> {
    let inner = any_val.value.as_ref()?;
    match inner {
        any_value::Value::StringValue(s) => Some(Value::String(s.clone())),
        any_value::Value::BoolValue(b) => Some(Value::Bool(*b)),
        any_value::Value::IntValue(i) => Some(Value::Number((*i).into())),
        any_value::Value::DoubleValue(d) => serde_json::Number::from_f64(*d).map(Value::Number),
        any_value::Value::BytesValue(bytes) => Some(Value::String(BASE64_STD.encode(bytes))),
        any_value::Value::ArrayValue(arr) => Some(Value::Array(
            arr.values
                .iter()
                .filter_map(any_value_proto_to_json)
                .collect(),
        )),
        any_value::Value::KvlistValue(kvl) => {
            let mut map = Map::new();
            for kv in &kvl.values {
                if let Some(v) = kv.value.as_ref().and_then(any_value_proto_to_json) {
                    map.insert(kv.key.clone(), v);
                }
            }
            Some(Value::Object(map))
        }
        any_value::Value::StringValueStrindex(_) => None,
    }
}

pub(crate) fn format_le_bound(bound: f64) -> String {
    if bound.is_infinite() {
        if bound.is_sign_positive() {
            "+Inf".to_string()
        } else {
            "-Inf".to_string()
        }
    } else if bound.is_nan() {
        "NaN".to_string()
    } else {
        bound.to_string()
    }
}

fn non_zero_nanos_to_rfc3339(nanos: u64) -> Option<String> {
    if nanos == 0 {
        return None;
    }
    let i_nanos = i64::try_from(nanos).ok()?;
    let dt = DateTime::<Utc>::from_timestamp_nanos(i_nanos);
    Some(dt.to_rfc3339_opts(SecondsFormat::Millis, true))
}
