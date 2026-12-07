//! Production PromQL AST evaluator (`promql_parser` v0.11) over [`TelemetryStore`] metrics
//! and synthesized OpenTelemetry span RED series (`http_requests_total`,
//! `http_request_errors_total`, `http_request_duration_ms_bucket`, and
//! `http_request_duration_seconds_bucket`) (`product-plan.md §8`).

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime};

use chrono::DateTime;
use promql_parser::label::{Matchers, METRIC_NAME};
use promql_parser::parser::token::{
    T_ADD, T_ATAN2, T_AVG, T_BOTTOMK, T_COUNT, T_DIV, T_EQLC, T_GROUP, T_GTE, T_GTR, T_LAND, T_LOR,
    T_LSS, T_LTE, T_LUNLESS, T_MAX, T_MIN, T_MOD, T_MUL, T_NEQ, T_POW, T_QUANTILE, T_STDDEV,
    T_STDVAR, T_SUB, T_SUM, T_TOPK,
};
use promql_parser::parser::{
    AggregateExpr, AtModifier, BinModifier, BinaryExpr, Call, Expr, LabelModifier, MatrixSelector,
    Offset, SubqueryExpr, VectorMatchCardinality, VectorSelector,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::store::{MetricPoint, SpanRecord, TelemetryStore};
use crate::TelemetryError;

/// Default Prometheus instant-vector lookback delta (5 minutes).
const DEFAULT_LOOKBACK_DELTA_MS: i64 = 5 * 60 * 1_000;

/// Maximum number of evaluation steps permitted in a single `query_range` call.
const MAX_RANGE_STEPS: usize = 11_000;

/// Maximum cumulative AST / range / subquery evaluation steps permitted per PromQL query.
const MAX_EVAL_BUDGET: usize = 250_000;

/// Maximum AST recursion depth permitted during PromQL evaluation.
const MAX_EVAL_DEPTH: usize = 64;

const SPAN_DURATION_SECONDS_BUCKETS: &[f64] = &[
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

const SPAN_DURATION_MS_BUCKETS: &[f64] = &[
    5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1_000.0, 2_500.0, 5_000.0, 10_000.0,
];

/// Single instant-vector element produced by PromQL evaluation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromVectorSample {
    pub metric: BTreeMap<String, String>,
    pub timestamp_ms: i64,
    pub value: f64,
}

/// Single range-matrix series produced by PromQL `query_range` or `MatrixSelector`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromMatrixSeries {
    pub metric: BTreeMap<String, String>,
    /// Chronological `(timestamp_ms, value)` pairs.
    pub values: Vec<(i64, f64)>,
}

/// Typed PromQL evaluation result (`scalar`, `vector`, or `matrix`).
#[derive(Debug, Clone, PartialEq)]
pub enum PromEvalResult {
    Scalar { timestamp_ms: i64, value: f64 },
    Vector(Vec<PromVectorSample>),
    Matrix(Vec<PromMatrixSeries>),
}

impl PromEvalResult {
    /// Formats this result as a Prometheus HTTP API v1 JSON envelope
    /// (`{"status":"success","data":{"resultType":...,"result":...}}`).
    pub fn to_prometheus_api_json(&self) -> Value {
        match self {
            PromEvalResult::Scalar {
                timestamp_ms,
                value,
            } => json!({
                "status": "success",
                "data": {
                    "resultType": "scalar",
                    "result": [
                        (*timestamp_ms as f64) / 1_000.0,
                        format_prom_float(*value),
                    ]
                }
            }),
            PromEvalResult::Vector(samples) => {
                let items: Vec<Value> = samples
                    .iter()
                    .map(|s| {
                        json!({
                            "metric": s.metric,
                            "value": [
                                (s.timestamp_ms as f64) / 1_000.0,
                                format_prom_float(s.value),
                            ]
                        })
                    })
                    .collect();
                json!({
                    "status": "success",
                    "data": {
                        "resultType": "vector",
                        "result": items,
                    }
                })
            }
            PromEvalResult::Matrix(series_list) => {
                let items: Vec<Value> = series_list
                    .iter()
                    .map(|series| {
                        let vals: Vec<Value> = series
                            .values
                            .iter()
                            .map(|(ts_ms, v)| {
                                json!([(*ts_ms as f64) / 1_000.0, format_prom_float(*v)])
                            })
                            .collect();
                        json!({
                            "metric": series.metric,
                            "values": vals,
                        })
                    })
                    .collect();
                json!({
                    "status": "success",
                    "data": {
                        "resultType": "matrix",
                        "result": items,
                    }
                })
            }
        }
    }
}

/// Formats a floating-point value using Prometheus wire conventions (`"NaN"`, `"+Inf"`, `"-Inf"`).
pub fn format_prom_float(val: f64) -> String {
    if val.is_nan() {
        "NaN".to_string()
    } else if val.is_infinite() {
        if val.is_sign_positive() {
            "+Inf".to_string()
        } else {
            "-Inf".to_string()
        }
    } else if val == 0.0 {
        "0".to_string()
    } else {
        val.to_string()
    }
}

/// Minimum accepted Prometheus timestamp (`0000-01-01T00:00:00Z` in epoch ms).
const MIN_PROM_TIMESTAMP_MS: i64 = -62_135_596_800_000;

/// Maximum accepted Prometheus timestamp (`9999-12-31T23:59:59.999Z` in epoch ms).
const MAX_PROM_TIMESTAMP_MS: i64 = 253_402_300_799_999;

/// Parses a Prometheus HTTP API timestamp parameter (Unix seconds float/integer OR RFC3339) into
/// epoch milliseconds, rejecting out-of-range values that could overflow timestamp arithmetic.
pub fn parse_prom_timestamp_ms(raw: &str) -> Result<i64, TelemetryError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(TelemetryError::InvalidInput(
            "timestamp parameter must not be empty".to_string(),
        ));
    }
    if let Ok(secs) = trimmed.parse::<f64>() {
        if secs.is_finite() {
            let ms_f = (secs * 1_000.0).round();
            if ms_f >= (MIN_PROM_TIMESTAMP_MS as f64) && ms_f <= (MAX_PROM_TIMESTAMP_MS as f64) {
                return Ok(ms_f as i64);
            }
            return Err(TelemetryError::InvalidInput(format!(
                "Prometheus timestamp `{trimmed}` out of supported epoch range"
            )));
        }
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        let ms = dt.timestamp_millis();
        if (MIN_PROM_TIMESTAMP_MS..=MAX_PROM_TIMESTAMP_MS).contains(&ms) {
            return Ok(ms);
        }
        return Err(TelemetryError::InvalidInput(format!(
            "Prometheus timestamp `{trimmed}` out of supported epoch range"
        )));
    }
    Err(TelemetryError::InvalidInput(format!(
        "invalid Prometheus timestamp `{trimmed}`"
    )))
}

/// Parses a Prometheus `step` parameter (seconds float, e.g. `"15"` / `"0.5"`, or PromQL duration
/// string, e.g. `"15s"`, `"1m"`, `"5m"`, `"1h"`) into milliseconds.
pub fn parse_prom_step_ms(raw: &str) -> Result<i64, TelemetryError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(TelemetryError::InvalidInput(
            "step parameter must not be empty".to_string(),
        ));
    }
    if let Ok(secs) = trimmed.parse::<f64>() {
        if secs.is_finite() && secs > 0.0 {
            let ms = (secs * 1_000.0).round() as i64;
            if ms > 0 {
                return Ok(ms);
            }
        }
        return Err(TelemetryError::InvalidInput(format!(
            "step must be positive, got `{trimmed}`"
        )));
    }
    let dur = promql_parser::util::parse_duration(trimmed).map_err(|e| {
        TelemetryError::InvalidInput(format!("invalid Prometheus step duration `{trimmed}`: {e}"))
    })?;
    let ms = i64::try_from(dur.as_millis()).unwrap_or(i64::MAX);
    if ms <= 0 {
        return Err(TelemetryError::InvalidInput(
            "step duration must be > 0ms".to_string(),
        ));
    }
    Ok(ms)
}

#[derive(Debug, Clone)]
enum SeriesOrigin {
    /// Explicitly ingested metric samples in `otel_metrics`.
    Explicit,
    /// Monotonic cumulative counter/bucket series synthesized from `otel_spans` where
    /// `first_service_span_ms` marks when the service started emitting spans.
    SynthesizedCounter { first_service_span_ms: i64 },
}

#[derive(Debug, Clone)]
struct TimeSeries {
    labels: BTreeMap<String, String>,
    samples: Vec<(i64, f64)>,
    origin: SeriesOrigin,
}

#[derive(Debug)]
struct TelemetryCatalog {
    series: Vec<TimeSeries>,
    latest_timestamp_ms: Option<i64>,
}

impl TelemetryCatalog {
    fn from_store(store: &TelemetryStore) -> Result<Self, TelemetryError> {
        let raw_metrics = store.all_metrics_with_epoch()?;
        let raw_spans = store.all_spans_with_epoch()?;

        let mut latest_ts: Option<i64> = None;
        let mut explicit_by_labels: BTreeMap<BTreeMap<String, String>, Vec<(i64, f64)>> =
            BTreeMap::new();
        let mut explicit_service_metrics: BTreeSet<(String, String)> = BTreeSet::new();

        for (pt, ts_ms) in raw_metrics {
            if !pt.value.is_finite() {
                continue;
            }
            latest_ts = Some(latest_ts.map_or(ts_ms, |cur| cur.max(ts_ms)));
            explicit_service_metrics.insert((pt.service_name.clone(), pt.metric_name.clone()));

            let labels = build_metric_point_labels(&pt);
            let entry = explicit_by_labels.entry(labels).or_default();
            if let Some(last) = entry.last_mut() {
                if last.0 == ts_ms {
                    last.1 = pt.value;
                    continue;
                }
            }
            entry.push((ts_ms, pt.value));
        }

        let mut series = Vec::with_capacity(explicit_by_labels.len());
        for (labels, mut samples) in explicit_by_labels {
            samples.sort_by_key(|(ts, _)| *ts);
            series.push(TimeSeries {
                labels,
                samples,
                origin: SeriesOrigin::Explicit,
            });
        }

        if !raw_spans.is_empty() {
            for (_, ts_ms) in &raw_spans {
                latest_ts = Some(latest_ts.map_or(*ts_ms, |cur| cur.max(*ts_ms)));
            }
            synthesize_span_red_series(&raw_spans, &explicit_service_metrics, &mut series);
        }

        Ok(Self {
            series,
            latest_timestamp_ms: latest_ts,
        })
    }

    fn resolve_default_eval_ts(&self, now_ms: i64) -> i64 {
        let Some(max_ts) = self.latest_timestamp_ms else {
            return now_ms;
        };
        if (now_ms - max_ts).abs() <= DEFAULT_LOOKBACK_DELTA_MS {
            now_ms.max(max_ts)
        } else {
            max_ts
        }
    }
}

fn build_metric_point_labels(pt: &MetricPoint) -> BTreeMap<String, String> {
    let mut labels = pt.labels.clone();
    labels.insert(METRIC_NAME.to_string(), pt.metric_name.clone());
    if !labels.contains_key("service") && !pt.service_name.is_empty() {
        labels.insert("service".to_string(), pt.service_name.clone());
    }
    labels
}

fn synthesize_span_red_series(
    spans: &[(SpanRecord, i64)],
    explicit_service_metrics: &BTreeSet<(String, String)>,
    out_series: &mut Vec<TimeSeries>,
) {
    let mut spans_by_service: BTreeMap<String, Vec<&(SpanRecord, i64)>> = BTreeMap::new();
    for item in spans {
        spans_by_service
            .entry(item.0.service_name.clone())
            .or_default()
            .push(item);
    }

    for (service_name, svc_spans) in spans_by_service {
        let Some(first_span_ms) = svc_spans.first().map(|(_, ts)| *ts) else {
            continue;
        };

        let synth_reqs = !explicit_service_metrics
            .contains(&(service_name.clone(), "http_requests_total".to_string()));
        let synth_errs = !explicit_service_metrics.contains(&(
            service_name.clone(),
            "http_request_errors_total".to_string(),
        ));
        let synth_ms_bucket = !explicit_service_metrics.contains(&(
            service_name.clone(),
            "http_request_duration_ms_bucket".to_string(),
        ));
        let synth_sec_bucket = !explicit_service_metrics.contains(&(
            service_name.clone(),
            "http_request_duration_seconds_bucket".to_string(),
        ));

        // Key: (route, status) -> Vec<(ts_ms, delta)>
        let mut req_events: BTreeMap<(String, String), Vec<i64>> = BTreeMap::new();
        let mut err_events: BTreeMap<(String, String), Vec<i64>> = BTreeMap::new();
        // Key: route -> Vec<(ts_ms, duration_ms)>
        let mut dur_events_by_route: BTreeMap<String, Vec<(i64, f64)>> = BTreeMap::new();

        for (span, ts_ms) in svc_spans {
            let route = span
                .http_route
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| span.operation_name.trim())
                .to_string();
            let is_err = span.is_error || span.status_code >= 500;
            let status_str = if span.status_code > 0 {
                span.status_code.to_string()
            } else if is_err {
                "500".to_string()
            } else {
                "200".to_string()
            };

            if synth_reqs {
                req_events
                    .entry((route.clone(), status_str.clone()))
                    .or_default()
                    .push(*ts_ms);
            }
            if synth_errs && is_err {
                err_events
                    .entry((route.clone(), status_str))
                    .or_default()
                    .push(*ts_ms);
            }
            if synth_ms_bucket || synth_sec_bucket {
                let dur_ms = if span.duration_ms.is_finite() && span.duration_ms >= 0.0 {
                    span.duration_ms
                } else {
                    0.0
                };
                dur_events_by_route
                    .entry(route)
                    .or_default()
                    .push((*ts_ms, dur_ms));
            }
        }

        for ((route, status), timestamps) in req_events {
            let mut labels = BTreeMap::new();
            labels.insert(METRIC_NAME.to_string(), "http_requests_total".to_string());
            labels.insert("service".to_string(), service_name.clone());
            labels.insert("route".to_string(), route);
            labels.insert("status".to_string(), status);
            out_series.push(TimeSeries {
                labels,
                samples: cumulative_samples_from_timestamps(&timestamps),
                origin: SeriesOrigin::SynthesizedCounter {
                    first_service_span_ms: first_span_ms,
                },
            });
        }

        for ((route, status), timestamps) in err_events {
            let mut labels = BTreeMap::new();
            labels.insert(
                METRIC_NAME.to_string(),
                "http_request_errors_total".to_string(),
            );
            labels.insert("service".to_string(), service_name.clone());
            labels.insert("route".to_string(), route);
            labels.insert("status".to_string(), status);
            out_series.push(TimeSeries {
                labels,
                samples: cumulative_samples_from_timestamps(&timestamps),
                origin: SeriesOrigin::SynthesizedCounter {
                    first_service_span_ms: first_span_ms,
                },
            });
        }

        for (route, dur_events) in dur_events_by_route {
            if synth_ms_bucket {
                emit_synthesized_histogram_buckets(
                    out_series,
                    "http_request_duration_ms",
                    &service_name,
                    &route,
                    &dur_events,
                    SPAN_DURATION_MS_BUCKETS,
                    1.0,
                    first_span_ms,
                );
            }
            if synth_sec_bucket {
                emit_synthesized_histogram_buckets(
                    out_series,
                    "http_request_duration_seconds",
                    &service_name,
                    &route,
                    &dur_events,
                    SPAN_DURATION_SECONDS_BUCKETS,
                    0.001,
                    first_span_ms,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_synthesized_histogram_buckets(
    out_series: &mut Vec<TimeSeries>,
    base_metric: &str,
    service_name: &str,
    route: &str,
    dur_events: &[(i64, f64)],
    bounds: &[f64],
    unit_scale: f64,
    first_span_ms: i64,
) {
    let bucket_metric = format!("{base_metric}_bucket");
    for &bound in bounds {
        let matching_ts: Vec<i64> = dur_events
            .iter()
            .filter(|(_, d_ms)| (*d_ms * unit_scale) <= bound)
            .map(|(ts, _)| *ts)
            .collect();
        let mut labels = BTreeMap::new();
        labels.insert(METRIC_NAME.to_string(), bucket_metric.clone());
        labels.insert("service".to_string(), service_name.to_string());
        labels.insert("route".to_string(), route.to_string());
        labels.insert("le".to_string(), bound.to_string());
        out_series.push(TimeSeries {
            labels,
            samples: cumulative_samples_from_timestamps(&matching_ts),
            origin: SeriesOrigin::SynthesizedCounter {
                first_service_span_ms: first_span_ms,
            },
        });
    }

    let all_ts: Vec<i64> = dur_events.iter().map(|(ts, _)| *ts).collect();
    let mut inf_labels = BTreeMap::new();
    inf_labels.insert(METRIC_NAME.to_string(), bucket_metric);
    inf_labels.insert("service".to_string(), service_name.to_string());
    inf_labels.insert("route".to_string(), route.to_string());
    inf_labels.insert("le".to_string(), "+Inf".to_string());
    out_series.push(TimeSeries {
        labels: inf_labels,
        samples: cumulative_samples_from_timestamps(&all_ts),
        origin: SeriesOrigin::SynthesizedCounter {
            first_service_span_ms: first_span_ms,
        },
    });
}

fn cumulative_samples_from_timestamps(timestamps: &[i64]) -> Vec<(i64, f64)> {
    let mut out: Vec<(i64, f64)> = Vec::with_capacity(timestamps.len());
    let mut count = 0.0;
    for &ts in timestamps {
        count += 1.0;
        if let Some(last) = out.last_mut() {
            if last.0 == ts {
                last.1 = count;
                continue;
            }
        }
        out.push((ts, count));
    }
    out
}

/// Evaluates an instant PromQL query against `store` at `eval_time_ms` (defaulting to current UTC
/// or the latest stored telemetry timestamp when `None`).
pub fn evaluate_promql_instant(
    store: &TelemetryStore,
    query: &str,
    eval_time_ms: Option<i64>,
) -> Result<PromEvalResult, TelemetryError> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err(TelemetryError::InvalidInput(
            "PromQL query must not be empty".to_string(),
        ));
    }
    let expr = promql_parser::parser::parse(trimmed)
        .map_err(|e| TelemetryError::InvalidInput(format!("PromQL parse error: {e}")))?;

    let catalog = TelemetryCatalog::from_store(store)?;
    let now_ms = chrono::Utc::now().timestamp_millis();
    let ts_ms = eval_time_ms.unwrap_or_else(|| catalog.resolve_default_eval_ts(now_ms));

    let ctx = EvalContext {
        catalog: &catalog,
        eval_ts_ms: ts_ms,
        range_start_ms: ts_ms,
        range_end_ms: ts_ms,
        default_step_ms: 60_000,
        depth: 0,
    };
    let mut eval_budget = MAX_EVAL_BUDGET;

    match eval_expr(&expr, &ctx, &mut eval_budget)? {
        InternalVal::Scalar(v) => Ok(PromEvalResult::Scalar {
            timestamp_ms: ts_ms,
            value: v,
        }),
        InternalVal::Vector(v) => Ok(PromEvalResult::Vector(v)),
        InternalVal::Matrix(m) => Ok(PromEvalResult::Matrix(
            m.into_iter()
                .map(|ms| PromMatrixSeries {
                    metric: ms.metric,
                    values: ms.values,
                })
                .collect(),
        )),
    }
}

/// Evaluates a PromQL range query across `[start_ms, end_ms]` stepping by `step_ms`, returning
/// `PromEvalResult::Matrix`.
pub fn evaluate_promql_range(
    store: &TelemetryStore,
    query: &str,
    start_ms: i64,
    end_ms: i64,
    step_ms: i64,
) -> Result<PromEvalResult, TelemetryError> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err(TelemetryError::InvalidInput(
            "PromQL query must not be empty".to_string(),
        ));
    }
    if step_ms <= 0 {
        return Err(TelemetryError::InvalidInput(
            "query_range `step` must be greater than zero".to_string(),
        ));
    }
    if end_ms < start_ms {
        return Err(TelemetryError::InvalidInput(
            "query_range `end` must be >= `start`".to_string(),
        ));
    }
    let span_ms = end_ms.abs_diff(start_ms);
    let step_count_u64 = (span_ms / (step_ms as u64)).saturating_add(1);
    if step_count_u64 > MAX_RANGE_STEPS as u64 {
        return Err(TelemetryError::InvalidInput(format!(
            "query_range exceeded maximum resolution of {MAX_RANGE_STEPS} points"
        )));
    }
    let step_count = step_count_u64 as usize;

    let expr = promql_parser::parser::parse(trimmed)
        .map_err(|e| TelemetryError::InvalidInput(format!("PromQL parse error: {e}")))?;

    if matches!(expr, Expr::MatrixSelector(_) | Expr::Subquery(_)) {
        return Err(TelemetryError::InvalidInput(
            "range vector selector cannot be evaluated directly in query_range".to_string(),
        ));
    }

    let catalog = TelemetryCatalog::from_store(store)?;
    let mut matrix_map: BTreeMap<BTreeMap<String, String>, Vec<(i64, f64)>> = BTreeMap::new();
    let mut eval_budget = MAX_EVAL_BUDGET;

    for step_idx in 0..step_count {
        consume_eval_budget(&mut eval_budget, 1)?;
        let Some(cur_ts) = (step_idx as i64)
            .checked_mul(step_ms)
            .and_then(|offset| start_ms.checked_add(offset))
        else {
            break;
        };
        if cur_ts > end_ms {
            break;
        }
        let ctx = EvalContext {
            catalog: &catalog,
            eval_ts_ms: cur_ts,
            range_start_ms: start_ms,
            range_end_ms: end_ms,
            default_step_ms: step_ms,
            depth: 0,
        };
        match eval_expr(&expr, &ctx, &mut eval_budget)? {
            InternalVal::Scalar(v) => {
                matrix_map
                    .entry(BTreeMap::new())
                    .or_default()
                    .push((cur_ts, v));
            }
            InternalVal::Vector(samples) => {
                for sample in samples {
                    matrix_map
                        .entry(sample.metric)
                        .or_default()
                        .push((cur_ts, sample.value));
                }
            }
            InternalVal::Matrix(_) => {
                return Err(TelemetryError::InvalidInput(
                    "nested matrix output not valid in query_range".to_string(),
                ));
            }
        }
    }

    let series = matrix_map
        .into_iter()
        .map(|(metric, values)| PromMatrixSeries { metric, values })
        .collect();
    Ok(PromEvalResult::Matrix(series))
}

/// Lists all distinct sorted Prometheus label names across stored metrics and synthesized RED series.
pub fn list_prometheus_labels(store: &TelemetryStore) -> Result<Vec<String>, TelemetryError> {
    let catalog = TelemetryCatalog::from_store(store)?;
    let mut names = BTreeSet::new();
    for s in &catalog.series {
        for k in s.labels.keys() {
            names.insert(k.clone());
        }
    }
    Ok(names.into_iter().collect())
}

/// Lists all distinct sorted values for label `label_name` across stored metrics and synthesized RED series.
pub fn list_prometheus_label_values(
    store: &TelemetryStore,
    label_name: &str,
) -> Result<Vec<String>, TelemetryError> {
    let trimmed = label_name.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let catalog = TelemetryCatalog::from_store(store)?;
    let mut values = BTreeSet::new();
    for s in &catalog.series {
        if let Some(val) = s.labels.get(trimmed) {
            if !val.is_empty() {
                values.insert(val.clone());
            }
        }
    }
    Ok(values.into_iter().collect())
}

// ---------------------------------------------------------------------------
// AST Evaluator Internals
// ---------------------------------------------------------------------------

struct EvalContext<'a> {
    catalog: &'a TelemetryCatalog,
    eval_ts_ms: i64,
    range_start_ms: i64,
    range_end_ms: i64,
    default_step_ms: i64,
    depth: usize,
}

impl<'a> EvalContext<'a> {
    fn child(&self) -> Self {
        Self {
            catalog: self.catalog,
            eval_ts_ms: self.eval_ts_ms,
            range_start_ms: self.range_start_ms,
            range_end_ms: self.range_end_ms,
            default_step_ms: self.default_step_ms,
            depth: self.depth.saturating_add(1),
        }
    }
}

fn consume_eval_budget(eval_budget: &mut usize, cost: usize) -> Result<(), TelemetryError> {
    if cost > *eval_budget {
        return Err(TelemetryError::InvalidInput(format!(
            "PromQL query exceeded maximum evaluation budget of {MAX_EVAL_BUDGET} steps"
        )));
    }
    *eval_budget -= cost;
    Ok(())
}

#[derive(Debug, Clone)]
struct InternalMatrixSeries {
    metric: BTreeMap<String, String>,
    values: Vec<(i64, f64)>,
    window_start_ms: i64,
    window_end_ms: i64,
}

#[derive(Debug, Clone)]
enum InternalVal {
    Scalar(f64),
    Vector(Vec<PromVectorSample>),
    Matrix(Vec<InternalMatrixSeries>),
}

fn eval_expr(
    expr: &Expr,
    ctx: &EvalContext<'_>,
    eval_budget: &mut usize,
) -> Result<InternalVal, TelemetryError> {
    if ctx.depth > MAX_EVAL_DEPTH {
        return Err(TelemetryError::InvalidInput(format!(
            "PromQL query exceeded maximum recursion depth of {MAX_EVAL_DEPTH}"
        )));
    }
    consume_eval_budget(eval_budget, 1)?;

    match expr {
        Expr::NumberLiteral(nl) => Ok(InternalVal::Scalar(nl.val)),
        Expr::StringLiteral(_) => Err(TelemetryError::InvalidInput(
            "standalone string literal cannot be evaluated as a metric value".to_string(),
        )),
        Expr::Paren(p) => eval_expr(&p.expr, &ctx.child(), eval_budget),
        // `promql-parser` v0.11 folds unary `+` at parse time and only constructs
        // `Expr::Unary(UnaryExpr { expr })` for unary negation (`-`).
        Expr::Unary(u) => match eval_expr(&u.expr, &ctx.child(), eval_budget)? {
            InternalVal::Scalar(v) => Ok(InternalVal::Scalar(-v)),
            InternalVal::Vector(mut vec) => {
                for s in &mut vec {
                    s.metric.remove(METRIC_NAME);
                    s.value = -s.value;
                }
                Ok(InternalVal::Vector(vec))
            }
            InternalVal::Matrix(_) => Err(TelemetryError::InvalidInput(
                "unary negation is not supported on range vectors".to_string(),
            )),
        },
        Expr::VectorSelector(vs) => Ok(InternalVal::Vector(eval_vector_selector(vs, ctx))),
        Expr::MatrixSelector(ms) => Ok(InternalVal::Matrix(eval_matrix_selector(ms, ctx))),
        Expr::Subquery(sq) => Ok(InternalVal::Matrix(eval_subquery(
            sq,
            &ctx.child(),
            eval_budget,
        )?)),
        Expr::Call(call) => eval_call(call, &ctx.child(), eval_budget),
        Expr::Aggregate(agg) => eval_aggregate(agg, &ctx.child(), eval_budget),
        Expr::Binary(bin) => eval_binary(bin, &ctx.child(), eval_budget),
        Expr::Extension(ext) => Err(TelemetryError::InvalidInput(format!(
            "unsupported PromQL extension expression `{}`",
            ext.expr.name()
        ))),
    }
}

fn resolve_selector_time(
    base_eval_ms: i64,
    at: Option<&AtModifier>,
    offset: Option<&Offset>,
    ctx: &EvalContext<'_>,
) -> i64 {
    let anchored = match at {
        Some(AtModifier::Start) => ctx.range_start_ms,
        Some(AtModifier::End) => ctx.range_end_ms,
        Some(AtModifier::At(sys_time)) => sys_time
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_millis()).unwrap_or(base_eval_ms))
            .unwrap_or(base_eval_ms),
        None => base_eval_ms,
    };

    match offset {
        Some(Offset::Pos(d)) => anchored.saturating_sub(duration_to_ms(*d)),
        Some(Offset::Neg(d)) => anchored.saturating_add(duration_to_ms(*d)),
        None => anchored,
    }
}

fn duration_to_ms(dur: Duration) -> i64 {
    i64::try_from(dur.as_millis()).unwrap_or(i64::MAX)
}

fn series_matches_selector(series: &TimeSeries, vs: &VectorSelector) -> bool {
    if let Some(ref expected_name) = vs.name {
        let actual_name = series
            .labels
            .get(METRIC_NAME)
            .map(String::as_str)
            .unwrap_or("");
        if actual_name != expected_name {
            return false;
        }
    }
    matchers_match_labels(&vs.matchers, &series.labels)
}

fn matchers_match_labels(matchers: &Matchers, labels: &BTreeMap<String, String>) -> bool {
    if !matchers.or_matchers.is_empty() {
        return matchers.or_matchers.iter().any(|group| {
            group.iter().all(|m| {
                let val = labels.get(&m.name).map(String::as_str).unwrap_or("");
                m.is_match(val)
            })
        });
    }
    matchers.matchers.iter().all(|m| {
        let val = labels.get(&m.name).map(String::as_str).unwrap_or("");
        m.is_match(val)
    })
}

fn eval_vector_selector(vs: &VectorSelector, ctx: &EvalContext<'_>) -> Vec<PromVectorSample> {
    let target_ts = resolve_selector_time(ctx.eval_ts_ms, vs.at.as_ref(), vs.offset.as_ref(), ctx);
    let min_ts = target_ts.saturating_sub(DEFAULT_LOOKBACK_DELTA_MS);
    let mut out = Vec::new();

    for series in &ctx.catalog.series {
        if !series_matches_selector(series, vs) {
            continue;
        }

        match series.origin {
            SeriesOrigin::Explicit => {
                let idx = series.samples.partition_point(|(ts, _)| *ts <= target_ts);
                if idx == 0 {
                    continue;
                }
                let (sample_ts, sample_val) = series.samples[idx - 1];
                if sample_ts < min_ts {
                    continue;
                }
                out.push(PromVectorSample {
                    metric: series.labels.clone(),
                    timestamp_ms: target_ts,
                    value: sample_val,
                });
            }
            SeriesOrigin::SynthesizedCounter {
                first_service_span_ms,
            } => {
                if target_ts < first_service_span_ms {
                    continue;
                }
                let idx = series.samples.partition_point(|(ts, _)| *ts <= target_ts);
                let cum_val = if idx == 0 {
                    0.0
                } else {
                    series.samples[idx - 1].1
                };
                out.push(PromVectorSample {
                    metric: series.labels.clone(),
                    timestamp_ms: target_ts,
                    value: cum_val,
                });
            }
        }
    }

    out
}

fn eval_matrix_selector(ms: &MatrixSelector, ctx: &EvalContext<'_>) -> Vec<InternalMatrixSeries> {
    let window_end = resolve_selector_time(
        ctx.eval_ts_ms,
        ms.vs.at.as_ref(),
        ms.vs.offset.as_ref(),
        ctx,
    );
    let range_ms = duration_to_ms(ms.range).max(1);
    let window_start = window_end.saturating_sub(range_ms);
    let mut out = Vec::new();

    for series in &ctx.catalog.series {
        if !series_matches_selector(series, &ms.vs) {
            continue;
        }

        match series.origin {
            SeriesOrigin::Explicit => {
                let lo = series.samples.partition_point(|(ts, _)| *ts < window_start);
                let hi = series.samples.partition_point(|(ts, _)| *ts <= window_end);
                if lo >= hi {
                    continue;
                }
                out.push(InternalMatrixSeries {
                    metric: series.labels.clone(),
                    values: series.samples[lo..hi].to_vec(),
                    window_start_ms: window_start,
                    window_end_ms: window_end,
                });
            }
            SeriesOrigin::SynthesizedCounter {
                first_service_span_ms,
            } => {
                if window_end < first_service_span_ms {
                    continue;
                }
                let before_idx = series
                    .samples
                    .partition_point(|(ts, _)| *ts <= window_start);
                let count_at_start = if before_idx == 0 {
                    0.0
                } else {
                    series.samples[before_idx - 1].1
                };

                let end_idx = series.samples.partition_point(|(ts, _)| *ts <= window_end);
                let count_at_end = if end_idx == 0 {
                    0.0
                } else {
                    series.samples[end_idx - 1].1
                };

                let mut vals = Vec::with_capacity((end_idx.saturating_sub(before_idx)) + 2);
                vals.push((window_start, count_at_start));
                for &(ts, v) in &series.samples[before_idx..end_idx] {
                    if ts > window_start && ts < window_end {
                        vals.push((ts, v));
                    }
                }
                if window_end > window_start {
                    vals.push((window_end, count_at_end));
                }

                out.push(InternalMatrixSeries {
                    metric: series.labels.clone(),
                    values: vals,
                    window_start_ms: window_start,
                    window_end_ms: window_end,
                });
            }
        }
    }

    out
}

fn eval_subquery(
    sq: &SubqueryExpr,
    ctx: &EvalContext<'_>,
    eval_budget: &mut usize,
) -> Result<Vec<InternalMatrixSeries>, TelemetryError> {
    if ctx.depth > MAX_EVAL_DEPTH {
        return Err(TelemetryError::InvalidInput(format!(
            "PromQL query exceeded maximum recursion depth of {MAX_EVAL_DEPTH}"
        )));
    }
    let window_end = resolve_selector_time(ctx.eval_ts_ms, sq.at.as_ref(), sq.offset.as_ref(), ctx);
    let range_ms = duration_to_ms(sq.range).max(1);
    let step_ms = sq
        .step
        .map(duration_to_ms)
        .unwrap_or(ctx.default_step_ms)
        .max(1);
    // Align start to step multiples per Prometheus subquery rules without signed overflow
    let raw_start = window_end.saturating_sub(range_ms);
    let rem = raw_start.rem_euclid(step_ms);
    let window_start = if rem == 0 {
        raw_start
    } else {
        raw_start.checked_add(step_ms - rem).ok_or_else(|| {
            TelemetryError::InvalidInput("subquery start timestamp overflow".to_string())
        })?
    };

    let mut grouped: BTreeMap<BTreeMap<String, String>, Vec<(i64, f64)>> = BTreeMap::new();
    if window_start <= window_end {
        let span_ms = window_end.abs_diff(window_start);
        let step_count_u64 = (span_ms / (step_ms as u64)).saturating_add(1);
        if step_count_u64 > MAX_RANGE_STEPS as u64 {
            return Err(TelemetryError::InvalidInput(format!(
                "subquery exceeded maximum resolution of {MAX_RANGE_STEPS} points"
            )));
        }
        for step_idx in 0..(step_count_u64 as usize) {
            consume_eval_budget(eval_budget, 1)?;
            let Some(ts) = (step_idx as i64)
                .checked_mul(step_ms)
                .and_then(|offset| window_start.checked_add(offset))
            else {
                break;
            };
            if ts > window_end {
                break;
            }
            let sub_ctx = EvalContext {
                catalog: ctx.catalog,
                eval_ts_ms: ts,
                range_start_ms: window_start,
                range_end_ms: window_end,
                default_step_ms: step_ms,
                depth: ctx.depth.saturating_add(1),
            };
            match eval_expr(&sq.expr, &sub_ctx, eval_budget)? {
                InternalVal::Scalar(v) => {
                    grouped.entry(BTreeMap::new()).or_default().push((ts, v));
                }
                InternalVal::Vector(samples) => {
                    for s in samples {
                        grouped.entry(s.metric).or_default().push((ts, s.value));
                    }
                }
                InternalVal::Matrix(_) => {
                    return Err(TelemetryError::InvalidInput(
                        "subquery inner expression must return scalar or instant vector"
                            .to_string(),
                    ));
                }
            }
        }
    }

    Ok(grouped
        .into_iter()
        .map(|(metric, values)| InternalMatrixSeries {
            metric,
            values,
            window_start_ms: raw_start,
            window_end_ms: window_end,
        })
        .collect())
}

fn expect_scalar(
    expr: &Expr,
    ctx: &EvalContext<'_>,
    eval_budget: &mut usize,
    fn_name: &str,
) -> Result<f64, TelemetryError> {
    match eval_expr(expr, ctx, eval_budget)? {
        InternalVal::Scalar(v) => Ok(v),
        _ => Err(TelemetryError::InvalidInput(format!(
            "expected scalar argument in `{fn_name}`"
        ))),
    }
}

fn expect_vector(
    expr: &Expr,
    ctx: &EvalContext<'_>,
    eval_budget: &mut usize,
    fn_name: &str,
) -> Result<Vec<PromVectorSample>, TelemetryError> {
    match eval_expr(expr, ctx, eval_budget)? {
        InternalVal::Vector(v) => Ok(v),
        _ => Err(TelemetryError::InvalidInput(format!(
            "expected instant vector argument in `{fn_name}`"
        ))),
    }
}

fn expect_matrix(
    expr: &Expr,
    ctx: &EvalContext<'_>,
    eval_budget: &mut usize,
    fn_name: &str,
) -> Result<Vec<InternalMatrixSeries>, TelemetryError> {
    match eval_expr(expr, ctx, eval_budget)? {
        InternalVal::Matrix(m) => Ok(m),
        _ => Err(TelemetryError::InvalidInput(format!(
            "expected range vector argument in `{fn_name}`"
        ))),
    }
}

fn eval_call(
    call: &Call,
    ctx: &EvalContext<'_>,
    eval_budget: &mut usize,
) -> Result<InternalVal, TelemetryError> {
    let name = call.func.name;
    let args = &call.args.args;

    match name {
        "rate" | "increase" => {
            let matrix = expect_matrix(&args[0], ctx, eval_budget, name)?;
            let is_rate = name == "rate";
            let mut out = Vec::with_capacity(matrix.len());
            for mut series in matrix {
                if series.values.len() < 2 {
                    continue;
                }
                let first_ts = series.values[0].0;
                let first_val = series.values[0].1;
                let last_ts = series.values[series.values.len() - 1].0;
                if last_ts <= first_ts {
                    continue;
                }
                let mut total_delta = 0.0;
                let mut prev = first_val;
                for &(_, v) in &series.values[1..] {
                    if v < prev {
                        // Monotonic counter reset
                        total_delta += v;
                    } else {
                        total_delta += v - prev;
                    }
                    prev = v;
                }
                let sampled_secs = ((last_ts - first_ts) as f64) / 1_000.0;
                let window_secs =
                    ((series.window_end_ms - series.window_start_ms) as f64) / 1_000.0;
                let avg_gap = sampled_secs / ((series.values.len() - 1) as f64);

                // Prometheus standard linear extrapolation toward range start/end boundaries,
                // capped at counter zero on the start boundary.
                let mut duration_to_start =
                    ((first_ts - series.window_start_ms).max(0) as f64) / 1_000.0;
                if total_delta > 0.0 && first_val >= 0.0 {
                    let duration_to_zero = sampled_secs * (first_val / total_delta);
                    if duration_to_zero < duration_to_start {
                        duration_to_start = duration_to_zero;
                    }
                }
                let duration_to_end =
                    ((series.window_end_ms - last_ts).max(0) as f64) / 1_000.0;
                let extrapolation_threshold = avg_gap * 1.1;

                let mut extrapolate_to_interval = sampled_secs;
                if duration_to_start < extrapolation_threshold {
                    extrapolate_to_interval += duration_to_start;
                } else {
                    extrapolate_to_interval += avg_gap / 2.0;
                }
                if duration_to_end < extrapolation_threshold {
                    extrapolate_to_interval += duration_to_end;
                } else {
                    extrapolate_to_interval += avg_gap / 2.0;
                }

                let extrapolated_increase = total_delta * (extrapolate_to_interval / sampled_secs);
                let val = if is_rate {
                    if window_secs > 0.0 {
                        extrapolated_increase / window_secs
                    } else {
                        total_delta / sampled_secs
                    }
                } else {
                    extrapolated_increase
                };
                series.metric.remove(METRIC_NAME);
                out.push(PromVectorSample {
                    metric: series.metric,
                    timestamp_ms: ctx.eval_ts_ms,
                    value: val,
                });
            }
            Ok(InternalVal::Vector(out))
        }
        "irate" => {
            let matrix = expect_matrix(&args[0], ctx, eval_budget, name)?;
            let mut out = Vec::new();
            for mut series in matrix {
                if series.values.len() < 2 {
                    continue;
                }
                let prev = series.values[series.values.len() - 2];
                let last = series.values[series.values.len() - 1];
                if last.0 <= prev.0 {
                    continue;
                }
                let delta = if last.1 < prev.1 {
                    last.1
                } else {
                    last.1 - prev.1
                };
                let dt_secs = ((last.0 - prev.0) as f64) / 1_000.0;
                series.metric.remove(METRIC_NAME);
                out.push(PromVectorSample {
                    metric: series.metric,
                    timestamp_ms: ctx.eval_ts_ms,
                    value: delta / dt_secs,
                });
            }
            Ok(InternalVal::Vector(out))
        }
        "delta" => {
            let matrix = expect_matrix(&args[0], ctx, eval_budget, name)?;
            let mut out = Vec::new();
            for mut series in matrix {
                if series.values.len() < 2 {
                    continue;
                }
                let first = series.values[0];
                let last = series.values[series.values.len() - 1];
                if last.0 <= first.0 {
                    continue;
                }
                series.metric.remove(METRIC_NAME);
                out.push(PromVectorSample {
                    metric: series.metric,
                    timestamp_ms: ctx.eval_ts_ms,
                    value: last.1 - first.1,
                });
            }
            Ok(InternalVal::Vector(out))
        }
        "avg_over_time" | "sum_over_time" | "count_over_time" | "max_over_time"
        | "min_over_time" | "last_over_time" => {
            let matrix = expect_matrix(&args[0], ctx, eval_budget, name)?;
            let mut out = Vec::with_capacity(matrix.len());
            for mut series in matrix {
                if series.values.is_empty() {
                    continue;
                }
                let value = match name {
                    "count_over_time" => series.values.len() as f64,
                    "sum_over_time" => series.values.iter().map(|(_, v)| *v).sum::<f64>(),
                    "avg_over_time" => {
                        series.values.iter().map(|(_, v)| *v).sum::<f64>()
                            / (series.values.len() as f64)
                    }
                    "max_over_time" => series
                        .values
                        .iter()
                        .map(|(_, v)| *v)
                        .fold(f64::NEG_INFINITY, f64::max),
                    "min_over_time" => series
                        .values
                        .iter()
                        .map(|(_, v)| *v)
                        .fold(f64::INFINITY, f64::min),
                    "last_over_time" => series.values.last().map(|(_, v)| *v).unwrap_or(0.0),
                    _ => unreachable!(),
                };
                if name != "last_over_time" {
                    series.metric.remove(METRIC_NAME);
                }
                out.push(PromVectorSample {
                    metric: series.metric,
                    timestamp_ms: ctx.eval_ts_ms,
                    value,
                });
            }
            Ok(InternalVal::Vector(out))
        }
        "histogram_quantile" => {
            let phi = expect_scalar(&args[0], ctx, eval_budget, name)?;
            let buckets_vec = expect_vector(&args[1], ctx, eval_budget, name)?;
            Ok(InternalVal::Vector(eval_histogram_quantile(
                phi,
                &buckets_vec,
                ctx.eval_ts_ms,
            )))
        }
        "clamp_min" => {
            let mut vec = expect_vector(&args[0], ctx, eval_budget, name)?;
            let min_val = expect_scalar(&args[1], ctx, eval_budget, name)?;
            for s in &mut vec {
                s.metric.remove(METRIC_NAME);
                s.value = if min_val.is_nan() || s.value.is_nan() {
                    f64::NAN
                } else {
                    s.value.max(min_val)
                };
            }
            Ok(InternalVal::Vector(vec))
        }
        "clamp_max" => {
            let mut vec = expect_vector(&args[0], ctx, eval_budget, name)?;
            let max_val = expect_scalar(&args[1], ctx, eval_budget, name)?;
            for s in &mut vec {
                s.metric.remove(METRIC_NAME);
                s.value = if max_val.is_nan() || s.value.is_nan() {
                    f64::NAN
                } else {
                    s.value.min(max_val)
                };
            }
            Ok(InternalVal::Vector(vec))
        }
        "clamp" => {
            let mut vec = expect_vector(&args[0], ctx, eval_budget, name)?;
            let min_val = expect_scalar(&args[1], ctx, eval_budget, name)?;
            let max_val = expect_scalar(&args[2], ctx, eval_budget, name)?;
            if min_val > max_val {
                return Ok(InternalVal::Vector(Vec::new()));
            }
            for s in &mut vec {
                s.metric.remove(METRIC_NAME);
                s.value = if min_val.is_nan() || max_val.is_nan() || s.value.is_nan() {
                    f64::NAN
                } else {
                    s.value.clamp(min_val, max_val)
                };
            }
            Ok(InternalVal::Vector(vec))
        }
        "abs" => {
            let mut vec = expect_vector(&args[0], ctx, eval_budget, name)?;
            for s in &mut vec {
                s.metric.remove(METRIC_NAME);
                s.value = s.value.abs();
            }
            Ok(InternalVal::Vector(vec))
        }
        "round" => {
            let mut vec = expect_vector(&args[0], ctx, eval_budget, name)?;
            let to_nearest = if args.len() >= 2 {
                expect_scalar(&args[1], ctx, eval_budget, name)?
            } else {
                1.0
            };
            for s in &mut vec {
                s.metric.remove(METRIC_NAME);
                if to_nearest == 0.0 || to_nearest.is_nan() {
                    s.value = f64::NAN;
                } else {
                    let inv = 1.0 / to_nearest;
                    s.value = (s.value * inv + 0.5).floor() / inv;
                }
            }
            Ok(InternalVal::Vector(vec))
        }
        "ceil" | "floor" | "sqrt" | "exp" | "ln" => {
            let mut vec = expect_vector(&args[0], ctx, eval_budget, name)?;
            for s in &mut vec {
                s.metric.remove(METRIC_NAME);
                s.value = match name {
                    "ceil" => s.value.ceil(),
                    "floor" => s.value.floor(),
                    "sqrt" => s.value.sqrt(),
                    "exp" => s.value.exp(),
                    "ln" => s.value.ln(),
                    _ => unreachable!(),
                };
            }
            Ok(InternalVal::Vector(vec))
        }
        "vector" => {
            let v = expect_scalar(&args[0], ctx, eval_budget, name)?;
            Ok(InternalVal::Vector(vec![PromVectorSample {
                metric: BTreeMap::new(),
                timestamp_ms: ctx.eval_ts_ms,
                value: v,
            }]))
        }
        "scalar" => {
            let vec = expect_vector(&args[0], ctx, eval_budget, name)?;
            let val = if vec.len() == 1 {
                vec[0].value
            } else {
                f64::NAN
            };
            Ok(InternalVal::Scalar(val))
        }
        "time" => Ok(InternalVal::Scalar((ctx.eval_ts_ms as f64) / 1_000.0)),
        other => Err(TelemetryError::InvalidInput(format!(
            "unsupported PromQL function `{other}`"
        ))),
    }
}

fn eval_histogram_quantile(
    phi: f64,
    samples: &[PromVectorSample],
    eval_ts_ms: i64,
) -> Vec<PromVectorSample> {
    let mut groups: BTreeMap<BTreeMap<String, String>, Vec<(f64, f64)>> = BTreeMap::new();
    for s in samples {
        let Some(le_raw) = s.metric.get("le") else {
            continue;
        };
        let Some(bound) = parse_le_value(le_raw) else {
            continue;
        };
        let mut group_labels = s.metric.clone();
        group_labels.remove(METRIC_NAME);
        group_labels.remove("le");
        groups
            .entry(group_labels)
            .or_default()
            .push((bound, s.value));
    }

    let mut out = Vec::with_capacity(groups.len());
    for (metric, mut buckets) in groups {
        if phi.is_nan() || buckets.iter().any(|(_, c)| c.is_nan()) {
            out.push(PromVectorSample {
                metric,
                timestamp_ms: eval_ts_ms,
                value: f64::NAN,
            });
            continue;
        }
        if phi < 0.0 {
            out.push(PromVectorSample {
                metric,
                timestamp_ms: eval_ts_ms,
                value: f64::NEG_INFINITY,
            });
            continue;
        }
        if phi > 1.0 {
            out.push(PromVectorSample {
                metric,
                timestamp_ms: eval_ts_ms,
                value: f64::INFINITY,
            });
            continue;
        }

        buckets.sort_by(|a, b| a.0.total_cmp(&b.0));
        // Coalesce duplicate `le` bounds if any
        let mut deduped: Vec<(f64, f64)> = Vec::with_capacity(buckets.len());
        for (b, c) in buckets {
            if let Some(last) = deduped.last_mut() {
                if last.0 == b {
                    last.1 += c;
                    continue;
                }
            }
            deduped.push((b, c));
        }

        if deduped.len() < 2
            || !deduped
                .last()
                .is_some_and(|(b, _)| b.is_infinite() && b.is_sign_positive())
        {
            out.push(PromVectorSample {
                metric,
                timestamp_ms: eval_ts_ms,
                value: f64::NAN,
            });
            continue;
        }

        // Enforce monotonic cumulative bucket counts per Prometheus bucketQuantile
        let mut prev_c = 0.0f64;
        for (_, count) in &mut deduped {
            if *count < prev_c {
                *count = prev_c;
            } else {
                prev_c = *count;
            }
        }

        let total = deduped.last().map(|(_, c)| *c).unwrap_or(0.0);
        if total.is_nan() || total <= 0.0 {
            out.push(PromVectorSample {
                metric,
                timestamp_ms: eval_ts_ms,
                value: f64::NAN,
            });
            continue;
        }

        let rank = phi * total;
        let idx = deduped
            .iter()
            .position(|(_, c)| *c >= rank)
            .unwrap_or(deduped.len() - 1);

        let quantile_val = if idx == deduped.len() - 1 {
            deduped[deduped.len() - 2].0
        } else if idx == 0 && deduped[0].0 <= 0.0 {
            deduped[0].0
        } else {
            let b_upper = deduped[idx].0;
            let b_lower = if idx == 0 { 0.0 } else { deduped[idx - 1].0 };
            let c_lower = if idx == 0 { 0.0 } else { deduped[idx - 1].1 };
            let bucket_count = deduped[idx].1 - c_lower;
            if bucket_count <= 0.0 {
                b_upper
            } else {
                b_lower + (b_upper - b_lower) * ((rank - c_lower) / bucket_count)
            }
        };

        out.push(PromVectorSample {
            metric,
            timestamp_ms: eval_ts_ms,
            value: quantile_val,
        });
    }

    out
}

fn parse_le_value(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("+inf") || trimmed.eq_ignore_ascii_case("inf") {
        Some(f64::INFINITY)
    } else if trimmed.eq_ignore_ascii_case("-inf") {
        Some(f64::NEG_INFINITY)
    } else {
        let parsed = trimmed.parse::<f64>().ok()?;
        (!parsed.is_nan()).then_some(parsed)
    }
}

fn eval_aggregate(
    agg: &AggregateExpr,
    ctx: &EvalContext<'_>,
    eval_budget: &mut usize,
) -> Result<InternalVal, TelemetryError> {
    let input = expect_vector(&agg.expr, ctx, eval_budget, "aggregate")?;
    let op_id = agg.op.id();

    if matches!(op_id, T_TOPK | T_BOTTOMK) {
        let param_expr = agg.param.as_ref().ok_or_else(|| {
            TelemetryError::InvalidInput("topk/bottomk missing k parameter".to_string())
        })?;
        let k_f64 = expect_scalar(param_expr, ctx, eval_budget, "topk/bottomk")?;
        if k_f64.is_nan() || k_f64 < 1.0 {
            return Ok(InternalVal::Vector(Vec::new()));
        }
        let k = k_f64 as usize;
        let mut groups: BTreeMap<BTreeMap<String, String>, Vec<PromVectorSample>> = BTreeMap::new();
        for s in input {
            let key = compute_agg_group_labels(&s.metric, agg.modifier.as_ref());
            groups.entry(key).or_default().push(s);
        }
        let mut out = Vec::new();
        for (_, mut bucket) in groups {
            // Demote NaN strictly below all finite and infinite values so NaN never ranks above +Inf (topk) or below -Inf (bottomk).
            bucket.sort_by(|a, b| match (a.value.is_nan(), b.value.is_nan()) {
                (true, true) => std::cmp::Ordering::Equal,
                (true, false) => std::cmp::Ordering::Greater,
                (false, true) => std::cmp::Ordering::Less,
                (false, false) => {
                    if op_id == T_TOPK {
                        b.value.total_cmp(&a.value)
                    } else {
                        a.value.total_cmp(&b.value)
                    }
                }
            });
            out.extend(bucket.into_iter().take(k));
        }
        return Ok(InternalVal::Vector(out));
    }

    let opt_quantile = if op_id == T_QUANTILE {
        let param_expr = agg.param.as_ref().ok_or_else(|| {
            TelemetryError::InvalidInput("quantile aggregator missing parameter".to_string())
        })?;
        Some(expect_scalar(param_expr, ctx, eval_budget, "quantile")?)
    } else {
        None
    };

    let mut groups: BTreeMap<BTreeMap<String, String>, Vec<f64>> = BTreeMap::new();
    for s in input {
        let group_labels = compute_agg_group_labels(&s.metric, agg.modifier.as_ref());
        groups.entry(group_labels).or_default().push(s.value);
    }

    let mut out = Vec::with_capacity(groups.len());
    for (metric, mut vals) in groups {
        if vals.is_empty() {
            continue;
        }
        let value = match op_id {
            T_SUM => vals.iter().copied().sum::<f64>(),
            T_AVG => vals.iter().copied().sum::<f64>() / (vals.len() as f64),
            T_COUNT => vals.len() as f64,
            T_GROUP => 1.0,
            T_MIN => vals.iter().copied().fold(f64::INFINITY, f64::min),
            T_MAX => vals.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            T_STDVAR | T_STDDEV => {
                let mean = vals.iter().copied().sum::<f64>() / (vals.len() as f64);
                let var = vals
                    .iter()
                    .map(|v| {
                        let d = *v - mean;
                        d * d
                    })
                    .sum::<f64>()
                    / (vals.len() as f64);
                if op_id == T_STDDEV {
                    var.sqrt()
                } else {
                    var
                }
            }
            T_QUANTILE => {
                let q = opt_quantile.unwrap_or(0.5);
                if q.is_nan() {
                    f64::NAN
                } else if q < 0.0 {
                    f64::NEG_INFINITY
                } else if q > 1.0 {
                    f64::INFINITY
                } else {
                    vals.sort_by(|a, b| a.total_cmp(b));
                    let pos = q * ((vals.len() - 1) as f64);
                    let lo = pos.floor() as usize;
                    let hi = pos.ceil() as usize;
                    if lo == hi {
                        vals[lo]
                    } else {
                        vals[lo] + (vals[hi] - vals[lo]) * (pos - (lo as f64))
                    }
                }
            }
            _ => {
                return Err(TelemetryError::InvalidInput(format!(
                    "unsupported PromQL aggregation operator `{}`",
                    agg.op
                )))
            }
        };

        out.push(PromVectorSample {
            metric,
            timestamp_ms: ctx.eval_ts_ms,
            value,
        });
    }

    Ok(InternalVal::Vector(out))
}

fn compute_agg_group_labels(
    labels: &BTreeMap<String, String>,
    modifier: Option<&LabelModifier>,
) -> BTreeMap<String, String> {
    match modifier {
        Some(LabelModifier::Include(inc)) => {
            let mut out = BTreeMap::new();
            for key in &inc.labels {
                if let Some(v) = labels.get(key) {
                    out.insert(key.clone(), v.clone());
                }
            }
            out
        }
        Some(LabelModifier::Exclude(exc)) => {
            let excluded: BTreeSet<&str> = exc.labels.iter().map(String::as_str).collect();
            let mut out = BTreeMap::new();
            for (k, v) in labels {
                if k != METRIC_NAME && !excluded.contains(k.as_str()) {
                    out.insert(k.clone(), v.clone());
                }
            }
            out
        }
        None => BTreeMap::new(),
    }
}

fn eval_binary(
    bin: &BinaryExpr,
    ctx: &EvalContext<'_>,
    eval_budget: &mut usize,
) -> Result<InternalVal, TelemetryError> {
    let lhs = eval_expr(&bin.lhs, ctx, eval_budget)?;
    let rhs = eval_expr(&bin.rhs, ctx, eval_budget)?;
    let op_id = bin.op.id();
    let return_bool = bin.return_bool();
    let is_cmp = bin.op.is_comparison_operator();
    let is_set = bin.op.is_set_operator();

    match (lhs, rhs) {
        (InternalVal::Scalar(l), InternalVal::Scalar(r)) => {
            if is_cmp {
                let b = eval_cmp_op(op_id, l, r)?;
                Ok(InternalVal::Scalar(if b { 1.0 } else { 0.0 }))
            } else {
                Ok(InternalVal::Scalar(eval_arith_op(op_id, l, r)?))
            }
        }
        (InternalVal::Vector(vec), InternalVal::Scalar(r)) => {
            let mut out = Vec::with_capacity(vec.len());
            for mut s in vec {
                if is_cmp {
                    let matched = eval_cmp_op(op_id, s.value, r)?;
                    if return_bool {
                        s.metric.remove(METRIC_NAME);
                        s.value = if matched { 1.0 } else { 0.0 };
                        out.push(s);
                    } else if matched {
                        out.push(s);
                    }
                } else {
                    s.metric.remove(METRIC_NAME);
                    s.value = eval_arith_op(op_id, s.value, r)?;
                    out.push(s);
                }
            }
            Ok(InternalVal::Vector(out))
        }
        (InternalVal::Scalar(l), InternalVal::Vector(vec)) => {
            let mut out = Vec::with_capacity(vec.len());
            for mut s in vec {
                if is_cmp {
                    let matched = eval_cmp_op(op_id, l, s.value)?;
                    if return_bool {
                        s.metric.remove(METRIC_NAME);
                        s.value = if matched { 1.0 } else { 0.0 };
                        out.push(s);
                    } else if matched {
                        // In Prometheus `scalar <cmp> vector` without `bool`, surviving elements keep vector sample values.
                        out.push(s);
                    }
                } else {
                    s.metric.remove(METRIC_NAME);
                    s.value = eval_arith_op(op_id, l, s.value)?;
                    out.push(s);
                }
            }
            Ok(InternalVal::Vector(out))
        }
        (InternalVal::Vector(lvec), InternalVal::Vector(rvec)) => {
            if is_set {
                Ok(InternalVal::Vector(eval_set_vector_op(
                    op_id,
                    lvec,
                    rvec,
                    bin.modifier.as_ref(),
                )))
            } else {
                Ok(InternalVal::Vector(eval_matched_vector_op(
                    op_id,
                    is_cmp,
                    return_bool,
                    lvec,
                    rvec,
                    bin.modifier.as_ref(),
                    ctx.eval_ts_ms,
                )?))
            }
        }
        _ => Err(TelemetryError::InvalidInput(
            "binary expressions require scalar or instant vector operands".to_string(),
        )),
    }
}

fn eval_arith_op(op_id: u16, l: f64, r: f64) -> Result<f64, TelemetryError> {
    match op_id {
        T_ADD => Ok(l + r),
        T_SUB => Ok(l - r),
        T_MUL => Ok(l * r),
        T_DIV => Ok(l / r),
        T_MOD => Ok(l % r),
        T_POW => Ok(l.powf(r)),
        T_ATAN2 => Ok(l.atan2(r)),
        _ => Err(TelemetryError::InvalidInput(
            "unsupported PromQL arithmetic binary operator".to_string(),
        )),
    }
}

fn eval_cmp_op(op_id: u16, l: f64, r: f64) -> Result<bool, TelemetryError> {
    match op_id {
        T_EQLC => Ok(l == r),
        T_NEQ => Ok(l != r),
        T_GTR => Ok(l > r),
        T_GTE => Ok(l >= r),
        T_LSS => Ok(l < r),
        T_LTE => Ok(l <= r),
        _ => Err(TelemetryError::InvalidInput(
            "unsupported PromQL comparison binary operator".to_string(),
        )),
    }
}

fn compute_match_signature(
    labels: &BTreeMap<String, String>,
    modifier: Option<&BinModifier>,
) -> BTreeMap<String, String> {
    match modifier.and_then(|m| m.matching.as_ref()) {
        Some(LabelModifier::Include(on_labels)) => {
            let mut sig = BTreeMap::new();
            for k in &on_labels.labels {
                if k != METRIC_NAME {
                    if let Some(v) = labels.get(k) {
                        sig.insert(k.clone(), v.clone());
                    }
                }
            }
            sig
        }
        Some(LabelModifier::Exclude(ignoring_labels)) => {
            let ignored: BTreeSet<&str> =
                ignoring_labels.labels.iter().map(String::as_str).collect();
            let mut sig = BTreeMap::new();
            for (k, v) in labels {
                if k != METRIC_NAME && !ignored.contains(k.as_str()) {
                    sig.insert(k.clone(), v.clone());
                }
            }
            sig
        }
        None => {
            let mut sig = BTreeMap::new();
            for (k, v) in labels {
                if k != METRIC_NAME {
                    sig.insert(k.clone(), v.clone());
                }
            }
            sig
        }
    }
}

fn eval_set_vector_op(
    op_id: u16,
    lvec: Vec<PromVectorSample>,
    rvec: Vec<PromVectorSample>,
    modifier: Option<&BinModifier>,
) -> Vec<PromVectorSample> {
    let right_sigs: BTreeSet<BTreeMap<String, String>> = rvec
        .iter()
        .map(|r| compute_match_signature(&r.metric, modifier))
        .collect();

    match op_id {
        T_LAND => lvec
            .into_iter()
            .filter(|l| right_sigs.contains(&compute_match_signature(&l.metric, modifier)))
            .collect(),
        T_LUNLESS => lvec
            .into_iter()
            .filter(|l| !right_sigs.contains(&compute_match_signature(&l.metric, modifier)))
            .collect(),
        T_LOR => {
            let left_sigs: BTreeSet<BTreeMap<String, String>> = lvec
                .iter()
                .map(|l| compute_match_signature(&l.metric, modifier))
                .collect();
            let mut out = lvec;
            for r in rvec {
                if !left_sigs.contains(&compute_match_signature(&r.metric, modifier)) {
                    out.push(r);
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

fn eval_matched_vector_op(
    op_id: u16,
    is_cmp: bool,
    return_bool: bool,
    lvec: Vec<PromVectorSample>,
    rvec: Vec<PromVectorSample>,
    modifier: Option<&BinModifier>,
    eval_ts_ms: i64,
) -> Result<Vec<PromVectorSample>, TelemetryError> {
    let cardinality = modifier
        .map(|m| &m.card)
        .cloned()
        .unwrap_or(VectorMatchCardinality::OneToOne);

    let mut right_by_sig: BTreeMap<BTreeMap<String, String>, Vec<PromVectorSample>> =
        BTreeMap::new();
    for r in rvec {
        let sig = compute_match_signature(&r.metric, modifier);
        right_by_sig.entry(sig).or_default().push(r);
    }

    let mut out = Vec::new();
    let mut seen_matched_left_sigs: BTreeSet<BTreeMap<String, String>> = BTreeSet::new();
    let mut seen_output_labels: BTreeSet<BTreeMap<String, String>> = BTreeSet::new();

    for l in lvec {
        let sig = compute_match_signature(&l.metric, modifier);
        let Some(r_matches) = right_by_sig.get(&sig) else {
            continue;
        };

        match &cardinality {
            VectorMatchCardinality::OneToOne => {
                if r_matches.len() > 1 {
                    return Err(TelemetryError::InvalidInput(
                        "found duplicate series for the match group on the right-hand side of one-to-one binary operation; many-to-one matching must be explicit".to_string(),
                    ));
                }
                if !seen_matched_left_sigs.insert(sig.clone()) {
                    return Err(TelemetryError::InvalidInput(
                        "found duplicate series for the match group on the left-hand side of one-to-one binary operation; many-to-one matching must be explicit".to_string(),
                    ));
                }
            }
            VectorMatchCardinality::ManyToOne(_) => {
                if r_matches.len() > 1 {
                    return Err(TelemetryError::InvalidInput(
                        "found duplicate series for the match group on the right-hand side of many-to-one binary operation".to_string(),
                    ));
                }
            }
            VectorMatchCardinality::OneToMany(_) => {
                if !seen_matched_left_sigs.insert(sig.clone()) {
                    return Err(TelemetryError::InvalidInput(
                        "found duplicate series for the match group on the left-hand side of one-to-many binary operation".to_string(),
                    ));
                }
            }
            VectorMatchCardinality::ManyToMany => {}
        }

        for r in r_matches {
            let mut result_labels = match &cardinality {
                VectorMatchCardinality::OneToOne => sig.clone(),
                VectorMatchCardinality::ManyToOne(extra) => {
                    let mut m = l.metric.clone();
                    m.remove(METRIC_NAME);
                    for k in &extra.labels {
                        if let Some(v) = r.metric.get(k) {
                            m.insert(k.clone(), v.clone());
                        }
                    }
                    m
                }
                VectorMatchCardinality::OneToMany(extra) => {
                    let mut m = r.metric.clone();
                    m.remove(METRIC_NAME);
                    for k in &extra.labels {
                        if let Some(v) = l.metric.get(k) {
                            m.insert(k.clone(), v.clone());
                        }
                    }
                    m
                }
                VectorMatchCardinality::ManyToMany => sig.clone(),
            };

            if is_cmp {
                let matched = eval_cmp_op(op_id, l.value, r.value)?;
                if return_bool {
                    result_labels.remove(METRIC_NAME);
                    if !seen_output_labels.insert(result_labels.clone()) {
                        return Err(TelemetryError::InvalidInput(
                            "binary vector operation produced duplicate output label set"
                                .to_string(),
                        ));
                    }
                    out.push(PromVectorSample {
                        metric: result_labels,
                        timestamp_ms: eval_ts_ms,
                        value: if matched { 1.0 } else { 0.0 },
                    });
                } else if matched {
                    if matches!(cardinality, VectorMatchCardinality::OneToOne) {
                        if let Some(metric_name) = l.metric.get(METRIC_NAME) {
                            // Keep metric name only when matching did not project via `on(...)`
                            if modifier.and_then(|m| m.matching.as_ref()).is_none() {
                                result_labels.insert(METRIC_NAME.to_string(), metric_name.clone());
                            }
                        }
                    }
                    if !seen_output_labels.insert(result_labels.clone()) {
                        return Err(TelemetryError::InvalidInput(
                            "binary vector operation produced duplicate output label set"
                                .to_string(),
                        ));
                    }
                    out.push(PromVectorSample {
                        metric: result_labels,
                        timestamp_ms: eval_ts_ms,
                        value: l.value,
                    });
                }
            } else {
                let value = eval_arith_op(op_id, l.value, r.value)?;
                if !seen_output_labels.insert(result_labels.clone()) {
                    return Err(TelemetryError::InvalidInput(
                        "binary vector operation produced duplicate output label set".to_string(),
                    ));
                }
                out.push(PromVectorSample {
                    metric: result_labels,
                    timestamp_ms: eval_ts_ms,
                    value,
                });
            }
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn promql_operators_aggregations_and_functions_comprehensive() {
        let store = TelemetryStore::open_in_memory().unwrap();
        let mut pts = Vec::new();
        for (svc, shard, t_sec, val) in [
            ("api", "a", 1000, 10.0),
            ("api", "a", 1060, 40.0),
            ("api", "b", 1000, 20.0),
            ("api", "b", 1060, 50.0),
        ] {
            let mut labels = BTreeMap::new();
            labels.insert("shard".to_string(), shard.to_string());
            pts.push(MetricPoint {
                service_name: svc.to_string(),
                metric_name: "jobs_total".to_string(),
                labels,
                value: val,
                recorded_at_utc: chrono::DateTime::<chrono::Utc>::from_timestamp(t_sec, 0)
                    .unwrap()
                    .to_rfc3339(),
            });
        }
        store.insert_metrics(&pts).unwrap();

        let eval_ms = Some(1_060_000);

        // Scalar arithmetic, unary negation, parens, modulo, comparison with bool
        let scalar_res =
            evaluate_promql_instant(&store, "-(10 + 5) * 2 + (17 % 5)", eval_ms).unwrap();
        assert_eq!(
            scalar_res,
            PromEvalResult::Scalar {
                timestamp_ms: 1_060_000,
                value: -28.0
            }
        );
        let cmp_bool = evaluate_promql_instant(&store, "10 >= bool 5", eval_ms).unwrap();
        assert_eq!(
            cmp_bool,
            PromEvalResult::Scalar {
                timestamp_ms: 1_060_000,
                value: 1.0
            }
        );

        // `without (shard)` aggregation over `increase`, `abs`, `clamp_max`, and vector filtering
        let without_res = evaluate_promql_instant(
            &store,
            "sum without (shard) (increase(jobs_total{shard!~\"z.*\"}[1m]))",
            eval_ms,
        )
        .unwrap();
        let PromEvalResult::Vector(v) = without_res else {
            panic!("expected vector");
        };
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].metric.get("service").map(String::as_str), Some("api"));
        assert!(!v[0].metric.contains_key("shard"));
        assert!((v[0].value - 60.0).abs() < 1e-6); // (40-10) + (50-20) = 60

        // Range over_time functions + abs + clamp_max + comparison filter
        let over_time_res = evaluate_promql_instant(
            &store,
            "clamp_max(abs(-max_over_time(jobs_total[2m])), 45) > 35",
            eval_ms,
        )
        .unwrap();
        let PromEvalResult::Vector(v_filtered) = over_time_res else {
            panic!("expected vector");
        };
        assert_eq!(v_filtered.len(), 2); // shard a max=40 -> 40, shard b max=50 -> clamped to 45

        let count_ot = evaluate_promql_instant(
            &store,
            "min(min_over_time(jobs_total[2m])) + max(count_over_time(jobs_total[2m])) + sum(sum_over_time(jobs_total[2m]))",
            eval_ms,
        )
        .unwrap();
        let PromEvalResult::Vector(v_combo) = count_ot else {
            panic!("expected vector");
        };
        // min(10, 20)=10 + max(2, 2)=2 + sum(50, 70)=120 => 132
        assert!((v_combo[0].value - 132.0).abs() < 1e-6);
    }

    #[test]
    fn query_range_and_subquery_reject_signed_i64_overflow_and_step_bypass() {
        let store = TelemetryStore::open_in_memory().unwrap();

        // Out-of-bounds epoch timestamps must be rejected rather than saturating to i64::MIN / i64::MAX
        assert!(parse_prom_timestamp_ms("1e20").is_err());
        assert!(parse_prom_timestamp_ms("-1e20").is_err());

        // Direct Rust call with (i64::MIN, i64::MAX, step >= 2) previously wrapped `(end - start)`
        // to `-1_i64` in release mode or panicked in debug mode; must cleanly return InvalidInput.
        let overflow_res = evaluate_promql_range(&store, "1", i64::MIN, i64::MAX, 2_000);
        assert!(
            overflow_res.is_err(),
            "extreme i64::MIN..i64::MAX range must be rejected without panic or wraparound"
        );

        let boundary_res = evaluate_promql_range(&store, "1", 0, i64::MAX, 1);
        assert!(boundary_res.is_err());

        // Subqueries exceeding MAX_RANGE_STEPS must also be rejected cleanly
        let subq_res = evaluate_promql_instant(
            &store,
            "max_over_time((1)[36500d:1s])",
            Some(1_700_000_000_000),
        );
        assert!(
            subq_res.is_err(),
            "oversized subquery resolution must be rejected by MAX_RANGE_STEPS"
        );
    }
}
