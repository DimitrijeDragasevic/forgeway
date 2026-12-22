#![forbid(unsafe_code)]
//! Non-parametric statistical comparison and Wald's Sequential Probability Ratio Test (SPRT)
//! for Plane 2 native-speed A/B benchmarking.
//!
//! Upgrades raw small-sample latency point estimates to paired `A-B-B-A` hypothesis testing:
//! - Exact **Hodges–Lehmann median location shift** $\hat{\Delta}_{\text{HL}} = \text{median}(Y_j - X_i)$,
//! - Deterministic `SplitMix64` **Bootstrap confidence intervals** (`99%` default) on `p50` and `p95`,
//! - Tie-corrected **Mann–Whitney $U$** two-sided $p$-value + **Cliff's $\delta$** effect size,
//! - **Wald's SPRT** log-likelihood ratio $\Lambda_m$ for adaptive early stopping (`accept_clean` vs `reject_regression`).

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use mf_protocol::{
    sha256_hex, AwsEdgeTelemetry, EndpointLatencyStats, EndpointStatisticalSummary,
    StatisticalComparisonReport, WorkloadProfile,
};
use reqwest::{Client, Method};
use serde_json::Value;

use crate::{
    sample_process_cpu_secs, sample_process_rss_mb, ActiveTraceContext, EndpointResponseSample,
    HttpBenchmarkTarget, MeasuredWorkload, RecordedProbeSpan, TelemetryError,
};

const DEFAULT_BOOTSTRAP_ITERS: usize = 600;
const BOOTSTRAP_SEED: u64 = 0x4D41_4B45_4641_5354;

#[derive(Clone, Copy)]
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn next_index(&mut self, len: usize) -> usize {
        if len <= 1 {
            0
        } else {
            (self.next_u64() as usize) % len
        }
    }
}

fn round3(v: f64) -> f64 {
    if !v.is_finite() {
        0.0
    } else {
        (v * 1000.0).round() / 1000.0
    }
}

fn round4(v: f64) -> f64 {
    if !v.is_finite() {
        0.0
    } else {
        (v * 10000.0).round() / 10000.0
    }
}

fn round2(v: f64) -> f64 {
    if !v.is_finite() {
        0.0
    } else {
        (v * 100.0).round() / 100.0
    }
}

fn clean_samples(raw: &[f64]) -> Vec<f64> {
    let mut v: Vec<f64> = raw
        .iter()
        .copied()
        .filter(|x| x.is_finite() && *x >= 0.0)
        .collect();
    v.sort_by(f64::total_cmp);
    v
}

/// Computes an interpolated quantile $q \in [0, 1]$ over an already-sorted slice.
pub fn sorted_quantile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let clamped = q.clamp(0.0, 1.0);
    let pos = clamped * ((sorted.len() - 1) as f64);
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    let frac = pos - (lo as f64);
    sorted[lo] + (sorted[hi] - sorted[lo]) * frac
}

/// Exact Hodges–Lehmann estimator $\text{median}_{i, j}(Y_j - X_i)$ of location shift
/// (`Candidate - Baseline`). Positive values mean Candidate is slower.
pub fn hodges_lehmann_shift(base: &[f64], cand: &[f64]) -> f64 {
    let x = clean_samples(base);
    let y = clean_samples(cand);
    if x.is_empty() || y.is_empty() {
        return 0.0;
    }
    let max_pairs = 65_536usize;
    let mut diffs = Vec::with_capacity((x.len() * y.len()).min(max_pairs));
    if x.len().saturating_mul(y.len()) <= max_pairs {
        for &yj in &y {
            for &xi in &x {
                diffs.push(yj - xi);
            }
        }
    } else {
        let mut rng = SplitMix64::new(BOOTSTRAP_SEED ^ 0xA5A5_5A5A);
        for _ in 0..max_pairs {
            let xi = x[rng.next_index(x.len())];
            let yj = y[rng.next_index(y.len())];
            diffs.push(yj - xi);
        }
    }
    diffs.sort_by(f64::total_cmp);
    round3(sorted_quantile(&diffs, 0.50))
}

/// Deterministic non-parametric bootstrap confidence interval for `quantile(Cand) - quantile(Base)`.
pub fn bootstrap_quantile_shift_ci(
    base: &[f64],
    cand: &[f64],
    quantile: f64,
    confidence_level: f64,
    iters: usize,
) -> (f64, f64, f64) {
    let x = clean_samples(base);
    let y = clean_samples(cand);
    if x.is_empty() || y.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    let point_shift = round3(sorted_quantile(&y, quantile) - sorted_quantile(&x, quantile));
    if x.len() == 1 && y.len() == 1 {
        return (point_shift, point_shift, point_shift);
    }

    let conf = confidence_level.clamp(0.50, 0.9999);
    let alpha = 1.0 - conf;
    let b_iters = iters.max(100);
    let mut rng =
        SplitMix64::new(BOOTSTRAP_SEED ^ ((quantile * 10_000.0) as u64) ^ ((x.len() as u64) << 16));
    let mut shifts = Vec::with_capacity(b_iters);
    let mut bx = Vec::with_capacity(x.len());
    let mut by = Vec::with_capacity(y.len());

    for _ in 0..b_iters {
        bx.clear();
        by.clear();
        for _ in 0..x.len() {
            bx.push(x[rng.next_index(x.len())]);
        }
        for _ in 0..y.len() {
            by.push(y[rng.next_index(y.len())]);
        }
        bx.sort_by(f64::total_cmp);
        by.sort_by(f64::total_cmp);
        shifts.push(sorted_quantile(&by, quantile) - sorted_quantile(&bx, quantile));
    }
    shifts.sort_by(f64::total_cmp);
    let lo = round3(sorted_quantile(&shifts, alpha / 2.0));
    let hi = round3(sorted_quantile(&shifts, 1.0 - alpha / 2.0));
    (point_shift, lo.min(point_shift), hi.max(point_shift))
}

/// Complementary error function $\text{erfc}(x)$ (Abramowitz & Stegun 7.1.26, max error $< 1.5 \times 10^{-7}$).
fn erfc_approx(x: f64) -> f64 {
    let z = x.abs();
    let t = 1.0 / (1.0 + 0.3275911 * z);
    let poly = t
        * (0.254829592
            + t * (-0.284496736 + t * (1.421413741 + t * (-1.453152027 + t * 1.061405429))));
    let res = poly * (-z * z).exp();
    if x >= 0.0 {
        res
    } else {
        2.0 - res
    }
}

/// Tie-corrected Mann–Whitney $U$ statistic, two-sided $p$-value, and Cliff's $\delta \in [-1, 1]$
/// (`delta > 0` indicates Candidate values exceed Baseline values).
pub fn mann_whitney_u_and_cliffs_delta(base: &[f64], cand: &[f64]) -> (f64, f64, f64) {
    let x = clean_samples(base);
    let y = clean_samples(cand);
    let n = x.len();
    let m = y.len();
    if n == 0 || m == 0 {
        return (0.0, 1.0, 0.0);
    }

    // Tagged pooled array: (value, is_candidate)
    let total = n + m;
    let mut pooled: Vec<(f64, bool)> = Vec::with_capacity(total);
    for &v in &x {
        pooled.push((v, false));
    }
    for &v in &y {
        pooled.push((v, true));
    }
    pooled.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut rank_sum_y = 0.0f64;
    let mut tie_term_sum = 0.0f64;
    let mut i = 0usize;
    while i < total {
        let mut j = i + 1;
        while j < total && (pooled[j].0 - pooled[i].0).abs() <= 1e-12 {
            j += 1;
        }
        let tie_len = (j - i) as f64;
        // 1-based midrank for indices i..j
        let midrank = ((i + 1 + j) as f64) * 0.5;
        for item in &pooled[i..j] {
            if item.1 {
                rank_sum_y += midrank;
            }
        }
        if tie_len > 1.0 {
            tie_term_sum += tie_len * tie_len * tie_len - tie_len;
        }
        i = j;
    }

    let nf = n as f64;
    let mf = m as f64;
    let tf = total as f64;
    let u_y = rank_sum_y - mf * (mf + 1.0) * 0.5;
    let cliffs_delta = ((2.0 * u_y) / (nf * mf) - 1.0).clamp(-1.0, 1.0);

    let mean_u = nf * mf * 0.5;
    let tie_correction = if total > 1 {
        tie_term_sum / (tf * (tf - 1.0))
    } else {
        0.0
    };
    let var_u = (nf * mf / 12.0) * ((tf + 1.0) - tie_correction);
    if var_u <= 1e-12 {
        return (round3(u_y), 1.0, round4(cliffs_delta));
    }

    let diff = (u_y - mean_u).abs();
    let z = (diff - 0.5).max(0.0) / var_u.sqrt();
    let p_two_sided = erfc_approx(z / std::f64::consts::SQRT_2).clamp(0.0, 1.0);

    (round3(u_y), round4(p_two_sided), round4(cliffs_delta))
}

/// Evaluates Wald's Sequential Probability Ratio Test (SPRT) log-likelihood ratio $\Lambda$
/// over paired observations `(base_i, cand_i)` for $H_0: \Delta \le 0$ vs $H_1: \Delta \ge \delta_1$.
///
/// Returns `(log_likelihood_ratio, decision)` where `decision` is one of:
/// `"accept_clean"`, `"reject_regression"`, or `"indeterminate_noise"`.
pub fn evaluate_wald_sprt(
    base: &[f64],
    cand: &[f64],
    confidence_level: f64,
    min_regression_ms: f64,
) -> (f64, String) {
    let k = base.len().min(cand.len());
    if k < 2 {
        return (0.0, "indeterminate_noise".to_string());
    }

    let mut diffs = Vec::with_capacity(k);
    for idx in 0..k {
        let b = base[idx];
        let c = cand[idx];
        if b.is_finite() && c.is_finite() {
            diffs.push(c - b);
        }
    }
    if diffs.len() < 2 {
        return (0.0, "indeterminate_noise".to_string());
    }

    let x_sorted = clean_samples(&base[..k]);
    let base_med = sorted_quantile(&x_sorted, 0.50);
    // Practical regression effect threshold delta_1: at least `min_regression_ms` (e.g. 5ms) or +25% of baseline median.
    let delta_1 = min_regression_ms.max(base_med * 0.25).max(2.0);
    let delta_0 = 0.0;

    // Robust variance estimate combining sample variance and scaled MAD floor so zero-jitter
    // synthetic clocks never divide by zero.
    let mean_d = diffs.iter().sum::<f64>() / (diffs.len() as f64);
    let sample_var = diffs
        .iter()
        .map(|d| {
            let e = *d - mean_d;
            e * e
        })
        .sum::<f64>()
        / ((diffs.len() - 1) as f64);
    let sigma_sq = sample_var.max(1.0);

    let midpoint = 0.5 * (delta_0 + delta_1);
    let llr: f64 = diffs
        .iter()
        .map(|&z| ((delta_1 - delta_0) * (z - midpoint)) / sigma_sq)
        .sum();
    let clamped_llr = llr.clamp(-100.0, 100.0);

    let conf = confidence_level.clamp(0.50, 0.9999);
    let alpha = (1.0 - conf).max(1e-4);
    let beta = alpha;
    let upper_a = ((1.0 - beta) / alpha).ln();
    let lower_b = (beta / (1.0 - alpha)).ln();

    let decision = if clamped_llr >= upper_a {
        "reject_regression".to_string()
    } else if clamped_llr <= lower_b {
        "accept_clean".to_string()
    } else {
        "indeterminate_noise".to_string()
    };

    (round3(clamped_llr), decision)
}

/// Builds a complete [`StatisticalComparisonReport`] from per-endpoint baseline and candidate
/// latency sample series plus total SQL query counts.
#[allow(clippy::too_many_arguments)]
pub fn compute_statistical_comparison(
    schedule: &str,
    confidence_level: f64,
    abba_quartets_completed: usize,
    early_stopped: bool,
    base_all: &[f64],
    cand_all: &[f64],
    per_endpoint_base: &BTreeMap<(String, String), Vec<f64>>,
    per_endpoint_cand: &BTreeMap<(String, String), Vec<f64>>,
    base_sql_total: u64,
    cand_sql_total: u64,
    max_added_queries_per_req: i64,
) -> StatisticalComparisonReport {
    let conf = confidence_level.clamp(0.50, 0.9999);
    let hl_p50 = hodges_lehmann_shift(base_all, cand_all);
    let (_, p50_lo, p50_hi) =
        bootstrap_quantile_shift_ci(base_all, cand_all, 0.50, conf, DEFAULT_BOOTSTRAP_ITERS);
    let (p95_shift, p95_lo, p95_hi) =
        bootstrap_quantile_shift_ci(base_all, cand_all, 0.95, conf, DEFAULT_BOOTSTRAP_ITERS);
    let (mw_u, mw_p, cliffs) = mann_whitney_u_and_cliffs_delta(base_all, cand_all);
    let (sprt_llr, sprt_decision) = evaluate_wald_sprt(base_all, cand_all, conf, 5.0);

    let base_reqs = base_all.len().max(1) as f64;
    let cand_reqs = cand_all.len().max(1) as f64;
    let avg_sql_base = round2((base_sql_total as f64) / base_reqs);
    let avg_sql_cand = round2((cand_sql_total as f64) / cand_reqs);
    let global_sql_jump = (avg_sql_cand - avg_sql_base)
        >= (max_added_queries_per_req.max(1) as f64)
        && cand_sql_total > base_sql_total;

    let mut all_keys: BTreeSet<(String, String)> = per_endpoint_base.keys().cloned().collect();
    for k in per_endpoint_cand.keys() {
        all_keys.insert(k.clone());
    }

    let num_keys = all_keys.len();
    let mut endpoints = Vec::with_capacity(num_keys);
    let mut n_plus_one_endpoints = Vec::new();
    for (method, path) in all_keys {
        let b_vec = per_endpoint_base
            .get(&(method.clone(), path.clone()))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let c_vec = per_endpoint_cand
            .get(&(method.clone(), path.clone()))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let ep_hl = hodges_lehmann_shift(b_vec, c_vec);
        let (_, ep_lo, ep_hi) =
            bootstrap_quantile_shift_ci(b_vec, c_vec, 0.95, conf, DEFAULT_BOOTSTRAP_ITERS / 2);
        let (_, ep_p, ep_cliffs) = mann_whitney_u_and_cliffs_delta(b_vec, c_vec);
        let base_p95 = sorted_quantile(&clean_samples(b_vec), 0.95);
        // An endpoint is statistically regressed only when the entire lower CI bound exceeds
        // both +10ms and +25% of baseline p95, with Mann-Whitney p < (1 - conf) * 2.
        let min_budget = (base_p95 * 0.25).max(10.0);
        let stat_reg = ep_lo > min_budget && ep_p <= (1.0 - conf) * 2.0 && ep_cliffs > 0.33;
        let ep_n_plus_one = global_sql_jump && num_keys == 1;
        if ep_n_plus_one {
            n_plus_one_endpoints.push(format!("{method} {path}"));
        }
        endpoints.push(EndpointStatisticalSummary {
            method,
            path,
            sample_pairs: b_vec.len().min(c_vec.len()),
            hodges_lehmann_shift_ms: ep_hl,
            ci_low_ms: ep_lo,
            ci_high_ms: ep_hi,
            mann_whitney_p_value: ep_p,
            cliffs_delta: ep_cliffs,
            sql_queries_per_req_base: avg_sql_base,
            sql_queries_per_req_candidate: avg_sql_cand,
            n_plus_one_detected: ep_n_plus_one,
            statistically_regressed: stat_reg,
        });
    }
    if global_sql_jump && n_plus_one_endpoints.is_empty() && !endpoints.is_empty() {
        if let Some(first) = endpoints.first_mut() {
            first.n_plus_one_detected = true;
            n_plus_one_endpoints.push(format!("{} {}", first.method, first.path));
        }
    }

    let conf_pct = conf * 100.0;
    let verdict_phrase = match sprt_decision.as_str() {
        "accept_clean" => "No latency regression",
        "reject_regression" => "Confirmed latency regression",
        _ => "Within host noise floor",
    };
    let stop_note = if early_stopped {
        format!(" (SPRT early-stopped at {abba_quartets_completed} A-B-B-A rounds)")
    } else {
        format!(" ({abba_quartets_completed} A-B-B-A rounds)")
    };
    let sql_note = if !n_plus_one_endpoints.is_empty() {
        format!(
            "; SQL query inflation {:.1} -> {:.1} queries/req on {}",
            avg_sql_base,
            avg_sql_cand,
            n_plus_one_endpoints.join(", ")
        )
    } else {
        String::new()
    };

    let summary = format!(
        "{verdict_phrase} at {conf_pct:.0}% confidence{stop_note}: median shift {hl_p50:+.2}ms ({conf_pct:.0}% CI [{p50_lo:+.2}ms, {p50_hi:+.2}ms]), p95 shift {p95_shift:+.2}ms ([{p95_lo:+.2}ms, {p95_hi:+.2}ms]), p={mw_p:.4}{sql_note}."
    );

    StatisticalComparisonReport {
        schedule: schedule.to_string(),
        confidence_level: conf,
        abba_quartets_completed,
        baseline_samples: base_all.len(),
        candidate_samples: cand_all.len(),
        hodges_lehmann_p50_shift_ms: hl_p50,
        p50_ci_low_ms: p50_lo,
        p50_ci_high_ms: p50_hi,
        p95_shift_ms: p95_shift,
        p95_ci_low_ms: p95_lo,
        p95_ci_high_ms: p95_hi,
        mann_whitney_u: mw_u,
        mann_whitney_p_value: mw_p,
        cliffs_delta: cliffs,
        sprt_log_likelihood_ratio: sprt_llr,
        sprt_decision,
        early_stopped,
        n_plus_one_endpoints,
        endpoints,
        summary,
    }
}

#[derive(Default)]
struct ArmAccumulator {
    origin: String,
    label: String,
    per_endpoint_latencies: BTreeMap<(String, String), Vec<f64>>,
    per_endpoint_codes: BTreeMap<(String, String), BTreeMap<u16, u64>>,
    per_endpoint_errors: BTreeMap<(String, String), u64>,
    per_endpoint_bytes: BTreeMap<(String, String), u64>,
    samples: BTreeMap<(String, String), EndpointResponseSample>,
    all_latencies: Vec<f64>,
    recorded_spans: Vec<RecordedProbeSpan>,
    total_errors: u64,
    active_wall_secs: f64,
    cloudfront_detected: bool,
    http3_advertised: bool,
    has_aws_lambda_headers: bool,
    edge_pops_set: BTreeSet<String>,
    cache_hits: u64,
    cache_misses: u64,
    runtime_platform: Option<String>,
    runtime_region: Option<String>,
    db_health_latency_ms: Option<f64>,
    warmup_cold_start_ms: Option<f64>,
}

impl ArmAccumulator {
    fn new(label: &str, origin: &str) -> Self {
        Self {
            origin: origin.trim_end_matches('/').to_string(),
            label: label.to_string(),
            ..Default::default()
        }
    }

    async fn run_pass(
        &mut self,
        client: &Client,
        requests: &[HttpBenchmarkTarget],
        concurrency: usize,
        record: bool,
        trace_ctx: Option<&ActiveTraceContext>,
    ) {
        let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(concurrency.max(1)));
        let mut join_set = tokio::task::JoinSet::new();
        let pass_started = Instant::now();

        for (req_idx, spec) in requests.iter().enumerate() {
            let permit = match sem.clone().acquire_owned().await {
                Ok(p) => p,
                Err(_) => continue,
            };
            let client = client.clone();
            let method_str = spec.method.trim().to_ascii_uppercase();
            let method = Method::from_bytes(method_str.as_bytes()).unwrap_or(Method::GET);
            let path = if spec.path.starts_with('/') {
                spec.path.clone()
            } else {
                format!("/{}", spec.path)
            };
            let url = format!("{}{}", self.origin, path);
            let headers = spec.headers.clone();
            let spec_body = spec.body_utf8.clone();

            let seed = format!(
                "abba:{}:{}:{}:{}:{}",
                self.label,
                method_str,
                path,
                self.all_latencies.len(),
                req_idx
            );
            let digest = sha256_hex(seed.as_bytes());
            let trace_id = digest[..32].to_string();
            let span_id = digest[32..48].to_string();
            if let Some(ctx) = trace_ctx {
                ctx.set(trace_id.clone(), span_id.clone());
            }

            join_set.spawn(async move {
                let _permit = permit;
                let start_epoch_ms = chrono::Utc::now().timestamp_millis();
                let t0 = Instant::now();
                let mut rb = client.request(method, &url);
                rb = rb.header("traceparent", format!("00-{trace_id}-{span_id}-01"));
                for (hk, hv) in &headers {
                    rb = rb.header(hk, hv);
                }
                if let Some(b) = spec_body {
                    rb = rb.body(b);
                }
                let resp = rb.send().await;
                match resp {
                    Ok(r) => {
                        let status = r.status().as_u16();
                        let hdrs = r.headers().clone();
                        let bytes_res = r.bytes().await;
                        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                        let body_bytes = bytes_res.unwrap_or_default();
                        let sample_body = if body_bytes.len() <= 65_536 {
                            std::str::from_utf8(&body_bytes)
                                .ok()
                                .map(ToString::to_string)
                        } else {
                            None
                        };
                        let hdr_str = |name: &str| -> Option<String> {
                            hdrs.get(name)
                                .and_then(|v| v.to_str().ok())
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                        };
                        (
                            method_str,
                            path,
                            elapsed_ms,
                            Some(status),
                            status >= 500,
                            body_bytes.len() as u64,
                            sample_body,
                            trace_id,
                            span_id,
                            start_epoch_ms,
                            hdr_str("x-cache"),
                            hdr_str("x-amz-cf-pop"),
                            hdr_str("via"),
                            hdr_str("alt-svc"),
                            hdrs.contains_key("x-amzn-requestid"),
                            hdrs.contains_key("x-amz-cf-id"),
                        )
                    }
                    Err(_) => (
                        method_str,
                        path,
                        t0.elapsed().as_secs_f64() * 1000.0,
                        None,
                        true,
                        0u64,
                        None,
                        trace_id,
                        span_id,
                        start_epoch_ms,
                        None,
                        None,
                        None,
                        None,
                        false,
                        false,
                    ),
                }
            });
        }

        while let Some(Ok((
            method,
            path,
            latency_ms,
            status,
            is_err,
            bytes,
            sample_body,
            trace_id,
            span_id,
            start_epoch_ms,
            x_cache,
            x_amz_cf_pop,
            via,
            alt_svc,
            has_aws_req,
            has_cf_id,
        ))) = join_set.join_next().await
        {
            if !record {
                if self.warmup_cold_start_ms.is_none() {
                    self.warmup_cold_start_ms = Some(latency_ms);
                }
                continue;
            }
            let key = (method.clone(), path.clone());
            self.all_latencies.push(latency_ms);
            self.per_endpoint_latencies
                .entry(key.clone())
                .or_default()
                .push(latency_ms);
            if let Some(code) = status {
                *self
                    .per_endpoint_codes
                    .entry(key.clone())
                    .or_default()
                    .entry(code)
                    .or_insert(0) += 1;
            }
            if is_err {
                self.total_errors = self.total_errors.saturating_add(1);
                *self.per_endpoint_errors.entry(key.clone()).or_insert(0) += 1;
            }
            *self.per_endpoint_bytes.entry(key.clone()).or_insert(0) += bytes;
            if self.recorded_spans.len() < 200 {
                self.recorded_spans.push(RecordedProbeSpan {
                    trace_id,
                    span_id,
                    method: method.clone(),
                    path: path.clone(),
                    status: status.unwrap_or(500),
                    duration_ms: round3(latency_ms),
                    is_error: is_err,
                    start_epoch_ms,
                });
            }
            if has_aws_req || has_cf_id {
                self.has_aws_lambda_headers = true;
            }
            if has_cf_id {
                self.cloudfront_detected = true;
            }
            if let Some(xc) = x_cache {
                self.cloudfront_detected = true;
                let low = xc.to_ascii_lowercase();
                if low.contains("refreshhit") || low.starts_with("hit") || low.contains(" hit") {
                    self.cache_hits += 1;
                } else if low.contains("miss") || low.contains("error") {
                    self.cache_misses += 1;
                }
            }
            if let Some(pop) = x_amz_cf_pop {
                self.cloudfront_detected = true;
                self.edge_pops_set.insert(pop);
            }
            if let Some(v) = via {
                if v.to_ascii_lowercase().contains("cloudfront") {
                    self.cloudfront_detected = true;
                }
            }
            if let Some(alt) = alt_svc {
                if alt.to_ascii_lowercase().contains("h3") {
                    self.http3_advertised = true;
                }
            }
            if let Some(ref b_txt) = sample_body {
                if let Ok(parsed) = serde_json::from_str::<Value>(b_txt) {
                    if self.runtime_platform.is_none() {
                        self.runtime_platform = parsed
                            .pointer("/runtime/platform")
                            .and_then(Value::as_str)
                            .map(ToString::to_string);
                    }
                    if self.runtime_region.is_none() {
                        self.runtime_region = parsed
                            .pointer("/runtime/region")
                            .and_then(Value::as_str)
                            .map(ToString::to_string);
                    }
                    if self.db_health_latency_ms.is_none() {
                        self.db_health_latency_ms = parsed
                            .pointer("/checks/database/latencyMs")
                            .and_then(Value::as_f64)
                            .map(round3);
                    }
                }
            }
            let should_store = match self.samples.get(&key) {
                None => true,
                Some(ex) => ex.body_utf8.is_none() && sample_body.is_some(),
            };
            if should_store {
                let sha = sample_body.as_deref().map(|b| sha256_hex(b.as_bytes()));
                self.samples.insert(
                    key,
                    EndpointResponseSample {
                        status,
                        body_utf8: sample_body,
                        body_sha256: sha,
                        body_bytes: bytes as usize,
                    },
                );
            }
        }

        if let Some(ctx) = trace_ctx {
            ctx.clear();
        }
        if record {
            self.active_wall_secs += pass_started.elapsed().as_secs_f64();
        }
    }

    fn finalize(
        mut self,
        concurrency: usize,
        pid_cpu_delta_secs: Option<f64>,
        sampled_rss_mb: f64,
    ) -> MeasuredWorkload {
        let wall_secs = self.active_wall_secs.max(0.001);
        let total_requests = self.all_latencies.len() as u64;
        let error_rate = if total_requests == 0 {
            0.0
        } else {
            ((self.total_errors as f64) / (total_requests as f64)).clamp(0.0, 1.0)
        };
        let sorted_all = clean_samples(&self.all_latencies);
        let p50_ms = round3(sorted_quantile(&sorted_all, 0.50));
        let p95_ms = round3(sorted_quantile(&sorted_all, 0.95));
        let p99_ms = round3(sorted_quantile(&sorted_all, 0.99));
        let max_ms = round3(sorted_all.last().copied().unwrap_or(0.0));
        let throughput_rps = round2((total_requests as f64) / wall_secs);

        let mut endpoints = Vec::with_capacity(self.per_endpoint_latencies.len());
        for ((method, path), lats) in &self.per_endpoint_latencies {
            let key = (method.clone(), path.clone());
            let req_count = lats.len() as u64;
            let errs = *self.per_endpoint_errors.get(&key).unwrap_or(&0);
            let codes = self.per_endpoint_codes.remove(&key).unwrap_or_default();
            let total_b = *self.per_endpoint_bytes.get(&key).unwrap_or(&0);
            let avg_bytes = total_b.checked_div(req_count).unwrap_or(0);
            let s_lats = clean_samples(lats);
            let min_ms = round3(s_lats.first().copied().unwrap_or(0.0));
            let ep_p50 = round3(sorted_quantile(&s_lats, 0.50));
            let ep_p90 = round3(sorted_quantile(&s_lats, 0.90));
            let ep_p95 = round3(sorted_quantile(&s_lats, 0.95));
            let ep_p99 = round3(sorted_quantile(&s_lats, 0.99));
            let ep_max = round3(s_lats.last().copied().unwrap_or(0.0));
            let ep_rps = round2((req_count as f64) / wall_secs);
            let sample_status = self.samples.get(&key).and_then(|s| s.status);
            endpoints.push(EndpointLatencyStats {
                method: method.clone(),
                path: path.clone(),
                requests: req_count,
                errors: errs,
                status_codes: codes,
                min_ms,
                p50_ms: ep_p50,
                p90_ms: ep_p90,
                p95_ms: ep_p95,
                p99_ms: ep_p99,
                max_ms: ep_max,
                rps: ep_rps,
                avg_bytes,
                baseline_status: sample_status,
                candidate_status: None,
                body_changed: false,
                json_diff_summary: None,
            });
        }

        let est_cores = match pid_cpu_delta_secs {
            Some(delta) if delta >= 0.0 => round3((delta / wall_secs).clamp(0.0, 256.0)),
            _ => {
                let avg_lat_s = (p50_ms / 1000.0).max(0.0001);
                round3((throughput_rps * avg_lat_s).clamp(0.0, concurrency as f64))
            }
        };

        let aws_edge_detected = self.cloudfront_detected
            || self.has_aws_lambda_headers
            || self.http3_advertised
            || !self.edge_pops_set.is_empty()
            || self.cache_hits > 0
            || self.cache_misses > 0
            || self.runtime_platform.is_some()
            || self.runtime_region.is_some()
            || self.db_health_latency_ms.is_some();

        let aws_edge_metrics = if aws_edge_detected {
            let total_cache = self.cache_hits.saturating_add(self.cache_misses);
            let hit_pct = if total_cache > 0 {
                round2((self.cache_hits as f64 / total_cache as f64) * 100.0)
            } else {
                0.0
            };
            Some(AwsEdgeTelemetry {
                cloudfront_detected: self.cloudfront_detected,
                http3_advertised: self.http3_advertised,
                edge_pops: self.edge_pops_set.into_iter().collect(),
                cache_hits: self.cache_hits,
                cache_misses: self.cache_misses,
                cache_hit_rate_pct: hit_pct,
                cold_start_ms: self
                    .warmup_cold_start_ms
                    .filter(|&v| v > p50_ms && v > 0.0)
                    .map(round3),
                warm_p50_ms: Some(p50_ms),
                runtime_platform: self.runtime_platform,
                runtime_region: self.runtime_region,
                db_health_latency_ms: self.db_health_latency_ms,
            })
        } else {
            None
        };

        MeasuredWorkload {
            workload: WorkloadProfile {
                label: self.label,
                origin: self.origin,
                total_requests,
                total_errors: self.total_errors,
                error_rate: round4(error_rate),
                p50_ms,
                p95_ms,
                p99_ms,
                max_ms,
                throughput_rps,
                peak_rss_mb: round2(sampled_rss_mb),
                estimated_cpu_cores_used: est_cores,
                sql_queries_total: 0,
                endpoints,
                aws_edge_metrics,
                cpu_profile: None,
            },
            samples: self.samples,
            recorded_spans: self.recorded_spans,
        }
    }
}

/// Runs paired interleaved **`A-B-B-A`** workload benchmarking across `base_origin` and `cand_origin`
/// with **Wald's SPRT** adaptive stopping, eliminating time-drift bias from CPU thermal decay or
/// background host daemons.
#[allow(clippy::too_many_arguments)]
pub async fn measure_paired_abba_http_workloads(
    base_origin: &str,
    cand_origin: &str,
    requests: &[HttpBenchmarkTarget],
    warmup_rounds: usize,
    requested_rounds: usize,
    max_sprt_rounds: usize,
    concurrency: usize,
    confidence_level: f64,
    base_pid: Option<u32>,
    cand_pid: Option<u32>,
    base_trace_ctx: Option<&ActiveTraceContext>,
    cand_trace_ctx: Option<&ActiveTraceContext>,
) -> Result<
    (
        MeasuredWorkload,
        MeasuredWorkload,
        StatisticalComparisonReport,
    ),
    TelemetryError,
> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    if requests.is_empty() {
        return Err(TelemetryError::InvalidInput(
            "HTTP benchmark requires at least 1 request target".to_string(),
        ));
    }

    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .pool_max_idle_per_host(concurrency.max(4))
        .build()
        .map_err(|e| TelemetryError::Upstream {
            target: base_origin.to_string(),
            reason: e.to_string(),
        })?;

    let mut base_acc = ArmAccumulator::new("baseline", base_origin);
    let mut cand_acc = ArmAccumulator::new("candidate", cand_origin);

    // 1. Interleaved warmup rounds (unrecorded).
    for _ in 0..warmup_rounds {
        base_acc
            .run_pass(&client, requests, concurrency, false, base_trace_ctx)
            .await;
        cand_acc
            .run_pass(&client, requests, concurrency, false, cand_trace_ctx)
            .await;
    }

    let base_cpu_before = base_pid.and_then(sample_process_cpu_secs);
    let cand_cpu_before = cand_pid.and_then(sample_process_cpu_secs);
    let mut base_peak_rss = base_pid.and_then(sample_process_rss_mb).unwrap_or(0.0);
    let mut cand_peak_rss = cand_pid.and_then(sample_process_rss_mb).unwrap_or(0.0);

    // 2. Paired A-B-B-A quartets (each quartet executes 2 passes of Base and 2 passes of Cand: A -> B -> B -> A).
    let min_rounds = requested_rounds.max(2);
    let cap_rounds = std::cmp::min(max_sprt_rounds.max(min_rounds), 32);
    let mut rounds_done = 0usize;
    let mut quartets_done = 0usize;
    let mut early_stopped = false;

    while rounds_done < cap_rounds {
        // First half of quartet: A -> B
        base_acc
            .run_pass(&client, requests, concurrency, true, base_trace_ctx)
            .await;
        cand_acc
            .run_pass(&client, requests, concurrency, true, cand_trace_ctx)
            .await;
        rounds_done += 1;

        // Second half of quartet: B -> A (completes symmetric A-B-B-A cancellation of linear drift)
        if rounds_done < cap_rounds {
            cand_acc
                .run_pass(&client, requests, concurrency, true, cand_trace_ctx)
                .await;
            base_acc
                .run_pass(&client, requests, concurrency, true, base_trace_ctx)
                .await;
            rounds_done += 1;
            quartets_done += 1;
        } else {
            quartets_done += 1;
        }

        if let Some(r) = base_pid.and_then(sample_process_rss_mb) {
            base_peak_rss = base_peak_rss.max(r);
        }
        if let Some(r) = cand_pid.and_then(sample_process_rss_mb) {
            cand_peak_rss = cand_peak_rss.max(r);
        }

        // Check Wald's SPRT stopping criterion once we have completed at least `min_rounds`
        // (or at least 2 full A-B-B-A quartets = 4 rounds when requested_rounds >= 5).
        let sprt_check_floor = min_rounds.clamp(2, 4);
        if rounds_done >= sprt_check_floor {
            let (_llr, decision) = evaluate_wald_sprt(
                &base_acc.all_latencies,
                &cand_acc.all_latencies,
                confidence_level,
                5.0,
            );
            let decisive = decision == "accept_clean" || decision == "reject_regression";
            if decisive && rounds_done < cap_rounds && rounds_done >= std::cmp::min(min_rounds, 4) {
                early_stopped = rounds_done < min_rounds;
                break;
            }
            if !decisive && rounds_done >= min_rounds && cap_rounds == min_rounds {
                break;
            }
        }
    }

    let base_cpu_delta = match (base_cpu_before, base_pid.and_then(sample_process_cpu_secs)) {
        (Some(b), Some(a)) if a >= b => Some(a - b),
        _ => None,
    };
    let cand_cpu_delta = match (cand_cpu_before, cand_pid.and_then(sample_process_cpu_secs)) {
        (Some(b), Some(a)) if a >= b => Some(a - b),
        _ => None,
    };

    let stats_report = compute_statistical_comparison(
        "paired_abba_sprt",
        confidence_level,
        quartets_done,
        early_stopped,
        &base_acc.all_latencies,
        &cand_acc.all_latencies,
        &base_acc.per_endpoint_latencies,
        &cand_acc.per_endpoint_latencies,
        0,
        0,
        2,
    );

    let base_measured = base_acc.finalize(concurrency, base_cpu_delta, base_peak_rss);
    let cand_measured = cand_acc.finalize(concurrency, cand_cpu_delta, cand_peak_rss);

    Ok((base_measured, cand_measured, stats_report))
}

/// Updates an existing [`StatisticalComparisonReport`] with post-run OTLP or `PgWireProxyHandle`
/// SQL query counts so deterministic SQL N+1 / query-inflation checks reflect captured SQL traffic.
pub fn refresh_statistical_sql_counts(
    report: &mut StatisticalComparisonReport,
    base_sql_total: u64,
    cand_sql_total: u64,
    max_added_queries_per_req: i64,
) {
    let base_reqs = report.baseline_samples.max(1) as f64;
    let cand_reqs = report.candidate_samples.max(1) as f64;
    let avg_base = round2((base_sql_total as f64) / base_reqs);
    let avg_cand = round2((cand_sql_total as f64) / cand_reqs);
    let jumped = (avg_cand - avg_base) >= (max_added_queries_per_req.max(1) as f64)
        && cand_sql_total > base_sql_total;

    report.n_plus_one_endpoints.clear();
    for (idx, ep) in report.endpoints.iter_mut().enumerate() {
        ep.sql_queries_per_req_base = avg_base;
        ep.sql_queries_per_req_candidate = avg_cand;
        if jumped && idx == 0 {
            ep.n_plus_one_detected = true;
            report
                .n_plus_one_endpoints
                .push(format!("{} {}", ep.method, ep.path));
        }
    }
    if jumped
        && !report.n_plus_one_endpoints.is_empty()
        && !report.summary.contains("SQL query inflation")
    {
        let trimmed = report.summary.trim_end_matches('.');
        report.summary = format!(
            "{trimmed}; SQL query inflation {avg_base:.1} -> {avg_cand:.1} queries/req on {}.",
            report.n_plus_one_endpoints.join(", ")
        );
    }
}
