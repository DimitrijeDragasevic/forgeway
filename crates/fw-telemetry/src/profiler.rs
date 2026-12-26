//! Hardware-Aware Performance Profiler, Build Speed Benchmarker, HTTP Workload
//! Benchmarker, Traffic-Tier Machine Sizing Recommendation Engine,
//! and Feature A/B Comparison Delta Evaluator.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, SecondsFormat, Utc};
use fw_protocol::{
    now_utc_rfc3339, sha256_hex, AwsEdgeTelemetry, AwsLiveDeploymentOverview, BuildTimingReport,
    CiStepReport, EmulatedTargetSpec, EndpointAggregateImpact, EndpointLatencyStats,
    FeatureAggregateRow, FeatureComparisonDelta, FeatureComparisonProfile,
    FeaturePortfolioAggregate, ForgewayConfig, HostHardwareProfile, MetricDistributionStats,
    TierAggregateSummary, TrafficTierRecommendation, WorkloadProfile,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::store::{MetricPoint, SpanRecord, TelemetryStore};
use crate::TelemetryError;

/// Single HTTP endpoint request specification for [`measure_http_workload`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpBenchmarkTarget {
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body_utf8: Option<String>,
}

impl HttpBenchmarkTarget {
    /// Creates a `GET` benchmark target for `path`.
    pub fn get(path: impl Into<String>) -> Self {
        Self {
            method: "GET".to_string(),
            path: normalize_path(path.into()),
            headers: BTreeMap::new(),
            body_utf8: None,
        }
    }

    /// Creates a benchmark target with an explicit HTTP `method` and `path`.
    pub fn new(method: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            method: method.into().trim().to_ascii_uppercase(),
            path: normalize_path(path.into()),
            headers: BTreeMap::new(),
            body_utf8: None,
        }
    }
}

/// Representative response sample captured for an endpoint during workload measurement,
/// used to compute A/B status/body diffs between baseline and candidate builds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointResponseSample {
    pub status: Option<u16>,
    pub body_utf8: Option<String>,
    pub body_sha256: Option<String>,
    pub body_bytes: usize,
}

/// Per-request W3C `traceparent` span metadata recorded during live HTTP workload probing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordedProbeSpan {
    pub trace_id: String,
    pub span_id: String,
    pub method: String,
    pub path: String,
    pub status: u16,
    pub duration_ms: f64,
    pub is_error: bool,
    pub start_epoch_ms: i64,
}

/// Complete output of [`measure_http_workload`], bundling the aggregated [`WorkloadProfile`],
/// per-endpoint representative response samples for A/B body diffing, and per-request W3C
/// `traceparent` probe spans for distributed trace correlation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeasuredWorkload {
    pub workload: WorkloadProfile,
    pub samples: BTreeMap<(String, String), EndpointResponseSample>,
    #[serde(default)]
    pub recorded_spans: Vec<RecordedProbeSpan>,
}

fn normalize_path(raw: String) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "/".to_string()
    } else if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    }
}

fn sanitize_nonneg(val: f64) -> f64 {
    if val.is_finite() && val >= 0.0 {
        val
    } else {
        0.0
    }
}

fn sanitize_finite(val: f64) -> f64 {
    if val.is_finite() {
        val
    } else {
        0.0
    }
}

fn round2(val: f64) -> f64 {
    let v = sanitize_finite(val);
    let r = (v * 100.0).round() / 100.0;
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

fn round3(val: f64) -> f64 {
    let v = sanitize_finite(val);
    let r = (v * 1000.0).round() / 1000.0;
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

fn round4(val: f64) -> f64 {
    let v = sanitize_finite(val);
    let r = (v * 10_000.0).round() / 10_000.0;
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

fn safe_pct_delta(base: f64, cand: f64) -> f64 {
    let b = sanitize_nonneg(base);
    let c = sanitize_nonneg(cand);
    if b <= 1e-9 {
        if c <= 1e-9 {
            0.0
        } else {
            100.0
        }
    } else {
        round2(((c - b) / b) * 100.0)
    }
}

/// Computes `(min, p50, p90, p95, p99, max)` latency percentiles from `samples` using
/// exact R-7 linear interpolation (NumPy / R / Prometheus standard).
///
/// Guarantees `0.0 <= min <= p50 <= p90 <= p95 <= p99 <= max` and strictly finite outputs.
pub fn compute_latency_percentiles(samples: &[f64]) -> (f64, f64, f64, f64, f64, f64) {
    let mut clean: Vec<f64> = samples
        .iter()
        .copied()
        .filter(|v| v.is_finite())
        .map(|v| v.max(0.0))
        .collect();
    if clean.is_empty() {
        return (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    }
    clean.sort_by(|a, b| a.total_cmp(b));
    let min = clean[0];
    let max = clean[clean.len() - 1];
    let p50 = linear_percentile(&clean, 0.50);
    let p90 = linear_percentile(&clean, 0.90);
    let p95 = linear_percentile(&clean, 0.95);
    let p99 = linear_percentile(&clean, 0.99);
    (
        round3(min),
        round3(p50),
        round3(p90),
        round3(p95),
        round3(p99),
        round3(max),
    )
}

/// Exact R-7 linear interpolation quantile over a pre-sorted non-empty slice.
fn linear_percentile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let pos = q.clamp(0.0, 1.0) * ((sorted.len() - 1) as f64);
    let lo = (pos.floor() as usize).min(sorted.len() - 1);
    let hi = (pos.ceil() as usize).min(sorted.len() - 1);
    if lo == hi {
        sorted[lo]
    } else {
        let frac = pos - (lo as f64);
        sorted[lo] + frac * (sorted[hi] - sorted[lo])
    }
}

/// Computes exact descriptive statistics (`count`, `min`, `p50`, `mean`, `p95`, `max`,
/// population `std_dev`, `sum`) over finite signed samples, rounded to `decimals` (2 or 3).
pub fn compute_distribution_stats(samples: &[f64], decimals: u8) -> MetricDistributionStats {
    let mut clean: Vec<f64> = samples.iter().copied().filter(|v| v.is_finite()).collect();
    if clean.is_empty() {
        return MetricDistributionStats::default();
    }
    clean.sort_by(|a, b| a.total_cmp(b));
    let count = clean.len();
    let sum: f64 = clean.iter().copied().sum();
    let mean = sum / (count as f64);
    let variance = clean
        .iter()
        .map(|v| {
            let d = *v - mean;
            d * d
        })
        .sum::<f64>()
        / (count as f64);
    let std_dev = variance.max(0.0).sqrt();
    let min = clean[0];
    let p50 = linear_percentile(&clean, 0.50);
    let p95 = linear_percentile(&clean, 0.95);
    let max = clean[count - 1];
    let r = |v: f64| if decimals <= 2 { round2(v) } else { round3(v) };
    MetricDistributionStats {
        count,
        min: r(min),
        p50: r(p50),
        mean: r(mean),
        p95: r(p95),
        max: r(max),
        std_dev: r(std_dev),
        sum: r(sum),
    }
}

// ---------------------------------------------------------------------------
// 1. Real Host Hardware Detection
// ---------------------------------------------------------------------------

/// Detects the live host hardware specifications (CPU model, core counts, RAM, disk,
/// load averages, normalized compute power index vs 4-vCPU AWS `m7g.xlarge`, and tier).
pub fn detect_host_hardware_profile() -> HostHardwareProfile {
    let os = std::env::consts::OS.to_string();
    let arch = std::env::consts::ARCH.to_string();
    let hostname = detect_hostname();

    let fallback_logical = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1)
        .max(1);

    let (cpu_model, physical_cores, logical_cores, total_ram_gib, available_ram_gib, load_avgs) =
        detect_os_cpu_mem_load(fallback_logical);

    let (disk_total_gib, disk_free_gib) = detect_disk_gib();
    let machine_tier = detect_machine_tier(&os);

    let compute_power_index = compute_host_power_index(
        &arch,
        &cpu_model,
        physical_cores,
        logical_cores,
        total_ram_gib,
    );

    HostHardwareProfile {
        hostname,
        os,
        arch,
        cpu_model,
        physical_cores: physical_cores.max(1),
        logical_cores: logical_cores.max(physical_cores.max(1)),
        total_ram_gib: round2(total_ram_gib.max(0.25)),
        available_ram_gib: round2(available_ram_gib.clamp(0.0, total_ram_gib.max(0.25))),
        disk_total_gib: round2(disk_total_gib.max(0.0)),
        disk_free_gib: round2(disk_free_gib.clamp(0.0, disk_total_gib.max(0.0))),
        load_avg_1m: round2(sanitize_nonneg(load_avgs.0)),
        load_avg_5m: round2(sanitize_nonneg(load_avgs.1)),
        load_avg_15m: round2(sanitize_nonneg(load_avgs.2)),
        compute_power_index,
        machine_tier,
    }
}

/// Computes a strictly positive, finite compute capacity index normalized relative to
/// a 4-vCPU AWS `m7g.xlarge` (`1.0`).
pub fn compute_host_power_index(
    arch: &str,
    cpu_model: &str,
    physical_cores: u32,
    logical_cores: u32,
    total_ram_gib: f64,
) -> f64 {
    let phys = physical_cores.max(1) as f64;
    let logi = logical_cores.max(physical_cores.max(1)) as f64;
    let smt_bonus = (logi - phys).max(0.0) * 0.25;
    let effective_cores = phys + smt_bonus;

    let model_lower = cpu_model.to_ascii_lowercase();
    let arch_lower = arch.to_ascii_lowercase();
    let ipc_factor = if model_lower.contains("apple m4") {
        1.48
    } else if model_lower.contains("apple m3") {
        1.38
    } else if model_lower.contains("apple m2") {
        1.28
    } else if model_lower.contains("apple m1") || model_lower.contains("apple") {
        1.20
    } else if arch_lower == "aarch64" || arch_lower == "arm64" {
        1.00
    } else {
        0.95
    };

    let ram = sanitize_nonneg(total_ram_gib).max(1.0);
    let ram_factor = (ram / 16.0).clamp(0.60, 1.50).powf(0.12);
    // 4-vCPU AWS m7g.xlarge (aarch64, 16 GiB RAM, 4 cores, ipc=1.0, ram_factor=1.0) => 1.00.
    let raw = (effective_cores / 4.0) * ipc_factor * ram_factor;
    round3(sanitize_nonneg(raw).clamp(0.10, 64.0))
}

fn run_cmd_stdout(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

fn detect_hostname() -> String {
    if let Some(h) = run_cmd_stdout("hostname", &[]) {
        return h;
    }
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "localhost".to_string())
}

fn detect_os_cpu_mem_load(fallback_logical: u32) -> (String, u32, u32, f64, f64, (f64, f64, f64)) {
    #[cfg(target_os = "macos")]
    {
        let cpu_model = run_cmd_stdout("sysctl", &["-n", "machdep.cpu.brand_string"])
            .or_else(|| run_cmd_stdout("sysctl", &["-n", "hw.model"]))
            .unwrap_or_else(|| format!("macOS {}", std::env::consts::ARCH));
        let physical = run_cmd_stdout("sysctl", &["-n", "hw.physicalcpu"])
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(fallback_logical);
        let logical = run_cmd_stdout("sysctl", &["-n", "hw.logicalcpu"])
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(fallback_logical);
        let mem_bytes = run_cmd_stdout("sysctl", &["-n", "hw.memsize"])
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(8 * 1024 * 1024 * 1024);
        let total_ram_gib = (mem_bytes as f64) / (1024.0 * 1024.0 * 1024.0);
        let available_ram_gib =
            detect_macos_available_ram_gib(total_ram_gib).unwrap_or(total_ram_gib * 0.5);
        let load_avgs = run_cmd_stdout("sysctl", &["-n", "vm.loadavg"])
            .map(|s| parse_loadavg_line(&s))
            .unwrap_or((0.0, 0.0, 0.0));
        (
            cpu_model,
            physical,
            logical,
            total_ram_gib,
            available_ram_gib,
            load_avgs,
        )
    }

    #[cfg(target_os = "linux")]
    {
        let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
        let (cpu_model, phys_parsed, logi_parsed) = parse_linux_cpuinfo(&cpuinfo, fallback_logical);
        let meminfo = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let (total_ram_gib, available_ram_gib) = parse_linux_meminfo(&meminfo);
        let load_raw = std::fs::read_to_string("/proc/loadavg").unwrap_or_default();
        let load_avgs = parse_loadavg_line(&load_raw);
        (
            cpu_model,
            phys_parsed,
            logi_parsed,
            total_ram_gib,
            available_ram_gib,
            load_avgs,
        )
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        (
            format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
            fallback_logical,
            fallback_logical,
            8.0,
            4.0,
            (0.0, 0.0, 0.0),
        )
    }
}

#[cfg(target_os = "macos")]
fn detect_macos_available_ram_gib(total_ram_gib: f64) -> Option<f64> {
    let raw = run_cmd_stdout("vm_stat", &[])?;
    let mut page_size: u64 = 4096;
    let mut free_pages: u64 = 0;
    let mut inactive_pages: u64 = 0;
    let mut speculative_pages: u64 = 0;
    let mut purgeable_pages: u64 = 0;

    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.split("page size of ").nth(1) {
            if let Some(num) = rest.split_whitespace().next() {
                if let Ok(ps) = num.parse::<u64>() {
                    if ps > 0 {
                        page_size = ps;
                    }
                }
            }
        }
        let parse_val = |prefix: &str| -> Option<u64> {
            trimmed
                .strip_prefix(prefix)
                .map(|r| r.trim().trim_end_matches('.'))
                .and_then(|n| n.parse::<u64>().ok())
        };
        if let Some(v) = parse_val("Pages free:") {
            free_pages = v;
        } else if let Some(v) = parse_val("Pages inactive:") {
            inactive_pages = v;
        } else if let Some(v) = parse_val("Pages speculative:") {
            speculative_pages = v;
        } else if let Some(v) = parse_val("Pages purgeable:") {
            purgeable_pages = v;
        }
    }

    let avail_bytes = free_pages
        .saturating_add(inactive_pages)
        .saturating_add(speculative_pages)
        .saturating_add(purgeable_pages)
        .saturating_mul(page_size);
    let avail_gib = (avail_bytes as f64) / (1024.0 * 1024.0 * 1024.0);
    Some(avail_gib.clamp(0.0, total_ram_gib))
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_linux_cpuinfo(raw: &str, fallback_logical: u32) -> (String, u32, u32) {
    let mut model = String::new();
    let mut logical = 0u32;
    let mut phys_core_pairs: std::collections::BTreeSet<(String, String)> =
        std::collections::BTreeSet::new();
    let mut cur_phys_id: Option<String> = None;
    let mut cur_core_id: Option<String> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if let (Some(p), Some(c)) = (cur_phys_id.take(), cur_core_id.take()) {
                phys_core_pairs.insert((p, c));
            }
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "processor" => logical = logical.saturating_add(1),
                "model name" | "hardware" if model.is_empty() && !val.is_empty() => {
                    model = val.to_string();
                }
                "physical id" => cur_phys_id = Some(val.to_string()),
                "core id" => cur_core_id = Some(val.to_string()),
                _ => {}
            }
        }
    }
    if let (Some(p), Some(c)) = (cur_phys_id.take(), cur_core_id.take()) {
        phys_core_pairs.insert((p, c));
    }

    let logical_final = if logical > 0 {
        logical
    } else {
        fallback_logical.max(1)
    };
    let physical_final = if !phys_core_pairs.is_empty() {
        phys_core_pairs.len() as u32
    } else {
        logical_final
    };
    let model_final = if model.is_empty() {
        format!("Linux {}", std::env::consts::ARCH)
    } else {
        model
    };
    (model_final, physical_final, logical_final)
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_linux_meminfo(raw: &str) -> (f64, f64) {
    let mut total_kib = 0u64;
    let mut avail_kib = 0u64;
    let mut free_kib = 0u64;
    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else { continue };
        let Some(val_str) = parts.next() else {
            continue;
        };
        let Ok(val) = val_str.parse::<u64>() else {
            continue;
        };
        match key {
            "MemTotal:" => total_kib = val,
            "MemAvailable:" => avail_kib = val,
            "MemFree:" => free_kib = val,
            _ => {}
        }
    }
    let total_gib = (total_kib as f64) / (1024.0 * 1024.0);
    let avail_source = if avail_kib > 0 { avail_kib } else { free_kib };
    let avail_gib = (avail_source as f64) / (1024.0 * 1024.0);
    if total_gib <= 0.0 {
        (8.0, 4.0)
    } else {
        (total_gib, avail_gib.clamp(0.0, total_gib))
    }
}

fn parse_loadavg_line(raw: &str) -> (f64, f64, f64) {
    let cleaned = raw.replace(['{', '}', ','], " ");
    let mut nums = cleaned
        .split_whitespace()
        .filter_map(|tok| tok.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0);
    let l1 = nums.next().unwrap_or(0.0);
    let l5 = nums.next().unwrap_or(l1);
    let l15 = nums.next().unwrap_or(l5);
    (l1, l5, l15)
}

fn detect_disk_gib() -> (f64, f64) {
    let Some(raw) = run_cmd_stdout("df", &["-k", "."]) else {
        return (0.0, 0.0);
    };
    parse_df_k_output(&raw)
}

pub(crate) fn parse_df_k_output(raw: &str) -> (f64, f64) {
    // Skip header line; join remaining lines in case filesystem name wraps.
    let mut lines = raw.lines();
    let _header = lines.next();
    let rest: Vec<&str> = lines.collect();
    let joined = rest.join(" ");
    let tokens: Vec<&str> = joined.split_whitespace().collect();
    // Standard `df -k` columns: Filesystem 1024-blocks Used Available Capacity ...
    // Find first run of 3 consecutive numeric tokens: (total_kib, used_kib, avail_kib).
    for window in tokens.windows(3) {
        if let (Ok(total_kib), Ok(_used_kib), Ok(avail_kib)) = (
            window[0].parse::<u64>(),
            window[1].parse::<u64>(),
            window[2].parse::<u64>(),
        ) {
            let total_gib = (total_kib as f64) / (1024.0 * 1024.0);
            let avail_gib = (avail_kib as f64) / (1024.0 * 1024.0);
            return (total_gib, avail_gib.min(total_gib));
        }
    }
    (0.0, 0.0)
}

fn detect_machine_tier(os: &str) -> String {
    for env_var in [
        "GITHUB_ACTIONS",
        "CI",
        "GITLAB_CI",
        "BUILDKITE",
        "CIRCLECI",
        "TF_BUILD",
    ] {
        if std::env::var(env_var)
            .map(|v| !v.trim().is_empty() && v.trim() != "0" && v.trim() != "false")
            .unwrap_or(false)
        {
            return "ci-runner".to_string();
        }
    }

    if os == "linux" {
        if Path::new("/sys/hypervisor/uuid").exists() {
            return "cloud-node".to_string();
        }
        if let Ok(vendor) = std::fs::read_to_string("/sys/class/dmi/id/sys_vendor") {
            let lower = vendor.to_ascii_lowercase();
            if lower.contains("amazon")
                || lower.contains("google")
                || lower.contains("microsoft")
                || lower.contains("digitalocean")
                || lower.contains("qemu")
                || lower.contains("xen")
            {
                return "cloud-node".to_string();
            }
        }
    }

    "workstation".to_string()
}

// ---------------------------------------------------------------------------
// 2. Real Command Build/Test Speed & RSS Profiler
// ---------------------------------------------------------------------------

/// Executes `command_argv` inside `working_dir` with optional `env` overrides, measuring
/// real wall-clock duration, peak RSS (MB), user/sys CPU ms, and exit status using
/// `/usr/bin/time -l` (macOS) or `/usr/bin/time -v` (Linux), with a clean fallback when
/// `/usr/bin/time` is unavailable.
pub fn measure_command_profile(
    label: impl Into<String>,
    command_argv: &[String],
    working_dir: &Path,
    env: &BTreeMap<String, String>,
) -> Result<BuildTimingReport, TelemetryError> {
    if command_argv.is_empty() || command_argv[0].trim().is_empty() {
        return Err(TelemetryError::InvalidInput(
            "command_argv must contain at least a program name".to_string(),
        ));
    }

    let label_str = label.into();
    let display_cmd = command_argv.join(" ");
    let time_bin = Path::new("/usr/bin/time");
    let use_time_wrapper =
        time_bin.is_file() && cfg!(any(target_os = "macos", target_os = "linux"));

    let start = Instant::now();
    let mut cmd = if use_time_wrapper {
        let mut c = Command::new(time_bin);
        #[cfg(target_os = "macos")]
        c.arg("-l");
        #[cfg(target_os = "linux")]
        c.arg("-v");
        c.args(command_argv);
        c
    } else {
        let mut c = Command::new(&command_argv[0]);
        c.args(&command_argv[1..]);
        c
    };

    cmd.current_dir(working_dir);
    for (k, v) in env {
        cmd.env(k, v);
    }

    let output = cmd.output()?;
    let elapsed_ms = start.elapsed().as_millis() as u64;
    let exit_code = output.status.code().unwrap_or(-1);
    let succeeded = output.status.success();

    let (peak_rss_mb, cpu_user_ms, cpu_sys_ms) = if use_time_wrapper {
        let stderr_str = String::from_utf8_lossy(&output.stderr);
        #[cfg(target_os = "macos")]
        {
            parse_macos_time_l_stderr(&stderr_str)
        }
        #[cfg(target_os = "linux")]
        {
            parse_linux_time_v_stderr(&stderr_str)
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = stderr_str;
            (0.0, 0, 0)
        }
    } else {
        (0.0, 0, 0)
    };

    Ok(BuildTimingReport {
        label: label_str,
        command: display_cmd,
        duration_ms: elapsed_ms,
        peak_rss_mb: round2(sanitize_nonneg(peak_rss_mb)),
        cpu_user_ms,
        cpu_sys_ms,
        exit_code,
        succeeded,
        artifact_size_bytes: None,
    })
}

/// Parses macOS `/usr/bin/time -l` stderr into `(peak_rss_mb, cpu_user_ms, cpu_sys_ms)`.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn parse_macos_time_l_stderr(stderr: &str) -> (f64, u64, u64) {
    let mut peak_rss_mb = 0.0f64;
    let mut user_ms = 0u64;
    let mut sys_ms = 0u64;

    for line in stderr.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("maximum resident set size") {
            if let Some(first_tok) = trimmed.split_whitespace().next() {
                if let Ok(bytes) = first_tok.parse::<u64>() {
                    // macOS `rusage.ru_maxrss` is reported in bytes.
                    peak_rss_mb = (bytes as f64) / (1024.0 * 1024.0);
                }
            }
        } else if lower.contains(" real ") && lower.contains(" user ") && lower.contains(" sys") {
            let parts: Vec<&str> = trimmed.split_whitespace().collect();
            for pair in parts.windows(2) {
                if pair[1].eq_ignore_ascii_case("user") {
                    if let Ok(secs) = pair[0].parse::<f64>() {
                        if secs.is_finite() && secs >= 0.0 {
                            user_ms = (secs * 1000.0).round() as u64;
                        }
                    }
                } else if pair[1].eq_ignore_ascii_case("sys") {
                    if let Ok(secs) = pair[0].parse::<f64>() {
                        if secs.is_finite() && secs >= 0.0 {
                            sys_ms = (secs * 1000.0).round() as u64;
                        }
                    }
                }
            }
        }
    }

    (peak_rss_mb, user_ms, sys_ms)
}

/// Parses GNU/Linux `/usr/bin/time -v` stderr into `(peak_rss_mb, cpu_user_ms, cpu_sys_ms)`.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_linux_time_v_stderr(stderr: &str) -> (f64, u64, u64) {
    let mut peak_rss_mb = 0.0f64;
    let mut user_ms = 0u64;
    let mut sys_ms = 0u64;

    for line in stderr.lines() {
        let trimmed = line.trim();
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if key.starts_with("maximum resident set size") {
                if let Ok(kbytes) = val.parse::<u64>() {
                    peak_rss_mb = (kbytes as f64) / 1024.0;
                }
            } else if key.starts_with("user time") {
                if let Ok(secs) = val.parse::<f64>() {
                    if secs.is_finite() && secs >= 0.0 {
                        user_ms = (secs * 1000.0).round() as u64;
                    }
                }
            } else if key.starts_with("system time") {
                if let Ok(secs) = val.parse::<f64>() {
                    if secs.is_finite() && secs >= 0.0 {
                        sys_ms = (secs * 1000.0).round() as u64;
                    }
                }
            }
        }
    }

    (peak_rss_mb, user_ms, sys_ms)
}

// ---------------------------------------------------------------------------
// 2b. Live Process OS RSS & CPU-Time Sampling
// ---------------------------------------------------------------------------

/// Samples the live OS resident set size (RSS) of process `pid` in MiB.
///
/// - On Linux: reads `VmRSS` from `/proc/<pid>/status`, falling back to `ps -o rss= -p <pid>`.
/// - On macOS: queries the kernel via `proc_pid_rusage(RUSAGE_INFO_V2)` (`ri_resident_size`),
///   falling back to `ps -o rss= -p <pid>`.
/// - On other Unix platforms: invokes `ps -o rss= -p <pid>`.
///
/// Returns `None` if `pid == 0`, the process does not exist, or OS inspection is unavailable.
pub fn sample_process_rss_mb(pid: u32) -> Option<f64> {
    if pid == 0 {
        return None;
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(raw) = std::fs::read_to_string(format!("/proc/{pid}/status")) {
            if let Some(mb) = parse_proc_status_rss_mb(&raw) {
                return Some(mb);
            }
        }
        sample_ps_rss_mb(pid)
    }

    #[cfg(target_os = "macos")]
    {
        if let Some((rss_bytes, _cpu_secs)) = sample_macos_pid_rusage(pid) {
            if rss_bytes > 0 {
                let mb = (rss_bytes as f64) / (1024.0 * 1024.0);
                if mb.is_finite() && mb > 0.0 {
                    return Some(round2(mb));
                }
            }
        }
        sample_ps_rss_mb(pid)
    }

    #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
    {
        sample_ps_rss_mb(pid)
    }

    #[cfg(not(unix))]
    {
        let _ = pid;
        None
    }
}

/// Samples the cumulative user + system CPU time (in seconds) consumed by process `pid`.
///
/// - On Linux: reads `utime` + `stime` ticks from `/proc/<pid>/stat` divided by `CLK_TCK`,
///   falling back to `ps -o time= -p <pid>`.
/// - On macOS: queries `proc_pid_rusage(RUSAGE_INFO_V2)` (`ri_user_time + ri_system_time`
///   scaled by `mach_timebase_info`), falling back to `ps -o time= -p <pid>`.
/// - On other Unix platforms: invokes `ps -o time= -p <pid>`.
pub fn sample_process_cpu_secs(pid: u32) -> Option<f64> {
    if pid == 0 {
        return None;
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(raw) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            if let Some(ticks) = parse_proc_stat_cpu_ticks(&raw) {
                let hz = linux_clk_tck_hz();
                let secs = (ticks as f64) / hz;
                if secs.is_finite() && secs >= 0.0 {
                    return Some(secs);
                }
            }
        }
        sample_ps_cpu_secs(pid)
    }

    #[cfg(target_os = "macos")]
    {
        if let Some((_rss_bytes, cpu_secs)) = sample_macos_pid_rusage(pid) {
            if cpu_secs.is_finite() && cpu_secs >= 0.0 {
                return Some(cpu_secs);
            }
        }
        sample_ps_cpu_secs(pid)
    }

    #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
    {
        sample_ps_cpu_secs(pid)
    }

    #[cfg(not(unix))]
    {
        let _ = pid;
        None
    }
}

#[cfg(unix)]
fn sample_ps_rss_mb(pid: u32) -> Option<f64> {
    let pid_str = pid.to_string();
    let out = run_cmd_stdout("ps", &["-o", "rss=", "-p", &pid_str])?;
    parse_ps_rss_kib_to_mb(&out)
}

#[cfg(unix)]
fn sample_ps_cpu_secs(pid: u32) -> Option<f64> {
    let pid_str = pid.to_string();
    let out = run_cmd_stdout("ps", &["-o", "time=", "-p", &pid_str])?;
    parse_ps_time_secs(&out)
}

#[cfg(any(unix, test))]
pub(crate) fn parse_ps_rss_kib_to_mb(raw: &str) -> Option<f64> {
    let kib: u64 = raw.split_whitespace().next()?.parse().ok()?;
    if kib == 0 {
        return None;
    }
    let mb = (kib as f64) / 1024.0;
    if mb.is_finite() && mb > 0.0 {
        Some(round2(mb))
    } else {
        None
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_proc_status_rss_mb(raw: &str) -> Option<f64> {
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kib: u64 = rest.split_whitespace().next()?.parse().ok()?;
            if kib == 0 {
                return None;
            }
            let mb = (kib as f64) / 1024.0;
            if mb.is_finite() && mb > 0.0 {
                return Some(round2(mb));
            }
        }
    }
    None
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_proc_stat_cpu_ticks(raw: &str) -> Option<u64> {
    // `/proc/<pid>/stat` wraps `comm` in parentheses, which may itself contain spaces or `)`.
    let close_paren = raw.rfind(')')?;
    let after = raw.get(close_paren + 1..)?.trim();
    let fields: Vec<&str> = after.split_whitespace().collect();
    // After `(comm)`, field index 0 is `state` (field 3), so `utime` (field 14) is index 11
    // and `stime` (field 15) is index 12.
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    Some(utime.saturating_add(stime))
}

#[cfg(target_os = "linux")]
fn linux_clk_tck_hz() -> f64 {
    const SC_CLK_TCK: i32 = 2;
    extern "C" {
        fn sysconf(name: i32) -> isize;
    }
    // SAFETY: `sysconf(_SC_CLK_TCK)` is a standard POSIX query with no pointer arguments.
    let ticks = unsafe { sysconf(SC_CLK_TCK) };
    if ticks > 0 {
        ticks as f64
    } else {
        100.0
    }
}

/// Parses `ps -o time=` output (`MM:SS.cc`, `HH:MM:SS`, or `D-HH:MM:SS`) into total CPU seconds.
#[cfg(any(unix, test))]
pub(crate) fn parse_ps_time_secs(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (days, hms) = match trimmed.split_once('-') {
        Some((d_str, rest)) => (d_str.trim().parse::<f64>().ok()?, rest.trim()),
        None => (0.0, trimmed),
    };
    let parts: Vec<&str> = hms.split(':').collect();
    let secs_in_day = match parts.as_slice() {
        [m_str, s_str] => {
            let m: f64 = m_str.trim().parse().ok()?;
            let s: f64 = s_str.trim().parse().ok()?;
            m * 60.0 + s
        }
        [h_str, m_str, s_str] => {
            let h: f64 = h_str.trim().parse().ok()?;
            let m: f64 = m_str.trim().parse().ok()?;
            let s: f64 = s_str.trim().parse().ok()?;
            h * 3600.0 + m * 60.0 + s
        }
        _ => return None,
    };
    let total = days * 86_400.0 + secs_in_day;
    if total.is_finite() && total >= 0.0 {
        Some(total)
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn sample_macos_pid_rusage(pid: u32) -> Option<(u64, f64)> {
    const RUSAGE_INFO_V2: i32 = 2;

    #[repr(C)]
    #[derive(Default)]
    struct RUsageInfoV2 {
        ri_uuid: [u8; 16],
        ri_user_time: u64,
        ri_system_time: u64,
        ri_pkg_idle_wkups: u64,
        ri_interrupt_wkups: u64,
        ri_pageins: u64,
        ri_wired_size: u64,
        ri_resident_size: u64,
        ri_phys_footprint: u64,
        ri_proc_start_abstime: u64,
        ri_proc_exit_abstime: u64,
        ri_child_user_time: u64,
        ri_child_system_time: u64,
        ri_child_pkg_idle_wkups: u64,
        ri_child_interrupt_wkups: u64,
        ri_child_pageins: u64,
        ri_child_elapsed_abstime: u64,
        ri_diskio_bytesread: u64,
        ri_diskio_byteswritten: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct MachTimebaseInfo {
        numer: u32,
        denom: u32,
    }

    extern "C" {
        fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut std::ffi::c_void) -> i32;
        fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
    }

    let pid_i32 = i32::try_from(pid).ok()?;
    let mut info = RUsageInfoV2::default();
    let mut tb = MachTimebaseInfo::default();
    // SAFETY: `info` matches Apple's `struct rusage_info_v2` ABI (`RUSAGE_INFO_V2 = 2`)
    // and `tb` matches `struct mach_timebase_info`; both pointers are valid for the call.
    let rc = unsafe {
        proc_pid_rusage(
            pid_i32,
            RUSAGE_INFO_V2,
            (&mut info as *mut RUsageInfoV2).cast::<std::ffi::c_void>(),
        )
    };
    if rc != 0 {
        return None;
    }
    let tb_rc = unsafe { mach_timebase_info(&mut tb) };
    let cpu_ticks = info.ri_user_time.saturating_add(info.ri_system_time);
    let cpu_ns = if tb_rc == 0 && tb.denom > 0 {
        (cpu_ticks as f64) * (tb.numer as f64) / (tb.denom as f64)
    } else {
        cpu_ticks as f64
    };
    let cpu_secs = cpu_ns / 1_000_000_000.0;
    Some((info.ri_resident_size, cpu_secs))
}

// ---------------------------------------------------------------------------
// 3. Concurrent HTTP Workload Benchmarker & A/B Response Differ
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct SingleRequestOutcome {
    dispatch_idx: usize,
    trace_id: String,
    span_id: String,
    start_epoch_ms: i64,
    method: String,
    path: String,
    latency_ms: f64,
    status: Option<u16>,
    is_error: bool,
    bytes: u64,
    sample_body: Option<String>,
    x_cache: Option<String>,
    x_amz_cf_pop: Option<String>,
    via: Option<String>,
    alt_svc: Option<String>,
    has_aws_request_id: bool,
    has_cf_id: bool,
}

static NEXT_TRACE_NONCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn generate_w3c_trace_and_span_ids(dispatch_idx: usize) -> (String, String) {
    let nonce = NEXT_TRACE_NONCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let now_ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let digest = sha256_hex(format!("fw-probe:{now_ns}:{dispatch_idx}:{nonce}").as_bytes());
    let trace_id = digest[..32].to_string();
    let span_id = digest[32..48].to_string();
    (trace_id, span_id)
}

fn header_value_string(headers: &reqwest::header::HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

/// Benchmarks real HTTP endpoints concurrently against `base_url` over `rounds` passes with
/// bounded `concurrency`, returning sorted latency percentiles, RPS, status counts,
/// sample responses for A/B diffing, and observed AWS CloudFront/Lambda edge telemetry.
pub async fn measure_http_workload(
    label: impl Into<String>,
    base_url: &str,
    requests: &[HttpBenchmarkTarget],
    rounds: usize,
    concurrency: usize,
) -> Result<MeasuredWorkload, TelemetryError> {
    measure_http_workload_with_warmup(label, base_url, requests, 0, rounds, concurrency).await
}

/// Benchmarks real HTTP endpoints with `warmup_rounds` unmeasured JIT/connection-pool warmup
/// passes prior to `rounds` measured steady-state passes. Cold-start latency is captured from
/// the very first warmup request (when `warmup_rounds > 0`) while steady-state percentiles
/// reflect strictly measured rounds.
pub async fn measure_http_workload_with_warmup(
    label: impl Into<String>,
    base_url: &str,
    requests: &[HttpBenchmarkTarget],
    warmup_rounds: usize,
    rounds: usize,
    concurrency: usize,
) -> Result<MeasuredWorkload, TelemetryError> {
    measure_http_workload_with_warmup_and_pid(
        label,
        base_url,
        requests,
        warmup_rounds,
        rounds,
        concurrency,
        None,
    )
    .await
}

/// Same as [`measure_http_workload_with_warmup`], additionally sampling live OS process RSS
/// and process CPU time delta across the timed measurement window when `target_pid` is given.
pub async fn measure_http_workload_with_warmup_and_pid(
    label: impl Into<String>,
    base_url: &str,
    requests: &[HttpBenchmarkTarget],
    warmup_rounds: usize,
    rounds: usize,
    concurrency: usize,
    target_pid: Option<u32>,
) -> Result<MeasuredWorkload, TelemetryError> {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let base = base_url.trim().trim_end_matches('/').to_string();
    if base.is_empty() || (!base.starts_with("http://") && !base.starts_with("https://")) {
        return Err(TelemetryError::InvalidUri {
            uri: base_url.to_string(),
            reason: "base_url must start with http:// or https://".to_string(),
        });
    }
    if requests.is_empty() {
        return Err(TelemetryError::InvalidInput(
            "requests must contain at least one HTTP endpoint".to_string(),
        ));
    }

    let rounds = rounds.max(1);
    let concurrency = concurrency.clamp(1, 256);

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| TelemetryError::Upstream {
            target: base.clone(),
            reason: format!("failed building reqwest client: {e}"),
        })?;

    let mut warmup_cold_start_ms: Option<f64> = None;
    if warmup_rounds > 0 {
        let warm_sem = Arc::new(Semaphore::new(concurrency));
        let mut warm_set: JoinSet<(usize, f64)> = JoinSet::new();
        let mut w_idx = 0usize;
        for _ in 0..warmup_rounds {
            for target in requests {
                let idx = w_idx;
                w_idx += 1;
                let sem_clone = Arc::clone(&warm_sem);
                let client_clone = client.clone();
                let method_str = target.method.trim().to_ascii_uppercase();
                let path_str = normalize_path(target.path.clone());
                let url = format!("{base}{path_str}");
                let headers = target.headers.clone();
                let body_opt = target.body_utf8.clone();
                warm_set.spawn(async move {
                    let Ok(_permit) = sem_clone.acquire_owned().await else {
                        return (idx, 0.0);
                    };
                    let method = reqwest::Method::from_bytes(method_str.as_bytes())
                        .unwrap_or(reqwest::Method::GET);
                    let mut req_builder = client_clone.request(method, &url);
                    for (k, v) in &headers {
                        req_builder = req_builder.header(k.as_str(), v.as_str());
                    }
                    if let Some(body) = body_opt {
                        req_builder = req_builder.body(body);
                    }
                    let t0 = Instant::now();
                    if let Ok(resp) = req_builder.send().await {
                        let _ = resp.bytes().await;
                    }
                    (idx, t0.elapsed().as_secs_f64() * 1000.0)
                });
            }
        }
        while let Some(res) = warm_set.join_next().await {
            if let Ok((0, lat)) = res {
                if lat.is_finite() && lat > 0.0 {
                    warmup_cold_start_ms = Some(round3(lat));
                }
            }
        }
    }

    let sem = Arc::new(Semaphore::new(concurrency));
    let mut join_set: JoinSet<SingleRequestOutcome> = JoinSet::new();

    let pid_rss_before_mb = target_pid.and_then(sample_process_rss_mb);
    let pid_cpu_before_secs = target_pid.and_then(sample_process_cpu_secs);
    let wall_start = Instant::now();
    let mut next_dispatch_idx = 0usize;

    for round_idx in 0..rounds {
        for target in requests {
            let dispatch_idx = next_dispatch_idx;
            next_dispatch_idx += 1;
            let sem_clone = Arc::clone(&sem);
            let client_clone = client.clone();
            let method_str = target.method.trim().to_ascii_uppercase();
            let path_str = normalize_path(target.path.clone());
            let url = format!("{base}{path_str}");
            let headers = target.headers.clone();
            let body_opt = target.body_utf8.clone();
            let path_no_query = path_str.split('?').next().unwrap_or(&path_str);
            let capture_sample = round_idx == 0
                || path_no_query == "/api/health"
                || path_no_query.ends_with("/api/health");

            join_set.spawn(async move {
                let (trace_id, span_id) = generate_w3c_trace_and_span_ids(dispatch_idx);
                let start_epoch_ms = Utc::now().timestamp_millis();
                let _permit = match sem_clone.acquire_owned().await {
                    Ok(p) => p,
                    Err(_) => {
                        return SingleRequestOutcome {
                            dispatch_idx,
                            trace_id,
                            span_id,
                            start_epoch_ms,
                            method: method_str,
                            path: path_str,
                            latency_ms: 0.0,
                            status: None,
                            is_error: true,
                            bytes: 0,
                            sample_body: None,
                            x_cache: None,
                            x_amz_cf_pop: None,
                            via: None,
                            alt_svc: None,
                            has_aws_request_id: false,
                            has_cf_id: false,
                        };
                    }
                };

                let method = reqwest::Method::from_bytes(method_str.as_bytes())
                    .unwrap_or(reqwest::Method::GET);
                let mut req_builder = client_clone.request(method, &url);
                let mut has_traceparent = false;
                for (k, v) in &headers {
                    if k.eq_ignore_ascii_case("traceparent") {
                        has_traceparent = true;
                    }
                    req_builder = req_builder.header(k.as_str(), v.as_str());
                }
                if !has_traceparent {
                    req_builder =
                        req_builder.header("traceparent", format!("00-{trace_id}-{span_id}-01"));
                }
                if let Some(body) = body_opt {
                    req_builder = req_builder.body(body);
                }

                let start_epoch_ms = Utc::now().timestamp_millis();
                let t0 = Instant::now();
                let resp_res = req_builder.send().await;
                match resp_res {
                    Ok(resp) => {
                        let code = resp.status().as_u16();
                        let x_cache = header_value_string(resp.headers(), "x-cache");
                        let x_amz_cf_pop = header_value_string(resp.headers(), "x-amz-cf-pop");
                        let via = header_value_string(resp.headers(), "via");
                        let alt_svc = header_value_string(resp.headers(), "alt-svc");
                        let has_aws_request_id = resp.headers().contains_key("x-amzn-requestid");
                        let has_cf_id = resp.headers().contains_key("x-amz-cf-id");
                        let bytes = resp.bytes().await.unwrap_or_default();
                        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                        let sample_body = if capture_sample {
                            let capped = &bytes[..bytes.len().min(64 * 1024)];
                            Some(String::from_utf8_lossy(capped).into_owned())
                        } else {
                            None
                        };
                        SingleRequestOutcome {
                            dispatch_idx,
                            trace_id,
                            span_id,
                            start_epoch_ms,
                            method: method_str,
                            path: path_str,
                            latency_ms: elapsed_ms,
                            status: Some(code),
                            is_error: code >= 500,
                            bytes: bytes.len() as u64,
                            sample_body,
                            x_cache,
                            x_amz_cf_pop,
                            via,
                            alt_svc,
                            has_aws_request_id,
                            has_cf_id,
                        }
                    }
                    Err(_) => {
                        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                        SingleRequestOutcome {
                            dispatch_idx,
                            trace_id,
                            span_id,
                            start_epoch_ms,
                            method: method_str,
                            path: path_str,
                            latency_ms: elapsed_ms,
                            status: None,
                            is_error: true,
                            bytes: 0,
                            sample_body: None,
                            x_cache: None,
                            x_amz_cf_pop: None,
                            via: None,
                            alt_svc: None,
                            has_aws_request_id: false,
                            has_cf_id: false,
                        }
                    }
                }
            });
        }
    }

    let mut per_endpoint_latencies: BTreeMap<(String, String), Vec<f64>> = BTreeMap::new();
    let mut per_endpoint_codes: BTreeMap<(String, String), BTreeMap<u16, u64>> = BTreeMap::new();
    let mut per_endpoint_errors: BTreeMap<(String, String), u64> = BTreeMap::new();
    let mut per_endpoint_bytes: BTreeMap<(String, String), u64> = BTreeMap::new();
    let mut samples: BTreeMap<(String, String), EndpointResponseSample> = BTreeMap::new();
    let mut all_latencies: Vec<f64> = Vec::with_capacity(requests.len() * rounds);
    let mut indexed_latencies: Vec<(usize, f64)> = Vec::with_capacity(requests.len() * rounds);
    let mut recorded_spans_indexed: Vec<(usize, RecordedProbeSpan)> =
        Vec::with_capacity((requests.len() * rounds).min(200));
    let mut total_errors = 0u64;

    let mut cloudfront_detected = false;
    let mut http3_advertised = false;
    let mut has_aws_lambda_headers = false;
    let mut edge_pops_set: BTreeSet<String> = BTreeSet::new();
    let mut cache_hits = 0u64;
    let mut cache_misses = 0u64;
    let mut runtime_platform: Option<String> = None;
    let mut runtime_region: Option<String> = None;
    let mut db_health_latency_ms: Option<f64> = None;

    while let Some(res) = join_set.join_next().await {
        let Ok(outcome) = res else {
            total_errors = total_errors.saturating_add(1);
            continue;
        };
        let key = (outcome.method.clone(), outcome.path.clone());
        all_latencies.push(outcome.latency_ms);
        indexed_latencies.push((outcome.dispatch_idx, outcome.latency_ms));
        if recorded_spans_indexed.len() < 200 {
            recorded_spans_indexed.push((
                outcome.dispatch_idx,
                RecordedProbeSpan {
                    trace_id: outcome.trace_id,
                    span_id: outcome.span_id,
                    method: outcome.method.clone(),
                    path: outcome.path.clone(),
                    status: outcome.status.unwrap_or(500),
                    duration_ms: round3(outcome.latency_ms),
                    is_error: outcome.is_error,
                    start_epoch_ms: outcome.start_epoch_ms,
                },
            ));
        }
        per_endpoint_latencies
            .entry(key.clone())
            .or_default()
            .push(outcome.latency_ms);
        if let Some(code) = outcome.status {
            *per_endpoint_codes
                .entry(key.clone())
                .or_default()
                .entry(code)
                .or_insert(0) += 1;
        }
        if outcome.is_error {
            total_errors = total_errors.saturating_add(1);
            *per_endpoint_errors.entry(key.clone()).or_insert(0) += 1;
        }
        *per_endpoint_bytes.entry(key.clone()).or_insert(0) += outcome.bytes;

        if outcome.has_aws_request_id || outcome.has_cf_id {
            has_aws_lambda_headers = true;
        }
        if outcome.has_cf_id {
            cloudfront_detected = true;
        }
        if let Some(ref xc) = outcome.x_cache {
            cloudfront_detected = true;
            let lower = xc.to_ascii_lowercase();
            if lower.contains("refreshhit") || lower.starts_with("hit") || lower.contains(" hit") {
                cache_hits = cache_hits.saturating_add(1);
            } else if lower.contains("miss") || lower.contains("error") {
                cache_misses = cache_misses.saturating_add(1);
            }
        }
        if let Some(ref pop) = outcome.x_amz_cf_pop {
            cloudfront_detected = true;
            edge_pops_set.insert(pop.clone());
        }
        if let Some(ref via_hdr) = outcome.via {
            if via_hdr.to_ascii_lowercase().contains("cloudfront") {
                cloudfront_detected = true;
            }
        }
        if let Some(ref alt) = outcome.alt_svc {
            if alt.to_ascii_lowercase().contains("h3") {
                http3_advertised = true;
            }
        }

        if let Some(ref body_str) = outcome.sample_body {
            let path_no_query = outcome.path.split('?').next().unwrap_or(&outcome.path);
            let is_health_route =
                path_no_query == "/api/health" || path_no_query.ends_with("/api/health");
            if is_health_route
                || (runtime_platform.is_none()
                    && runtime_region.is_none()
                    && db_health_latency_ms.is_none())
            {
                if let Ok(parsed_json) = serde_json::from_str::<Value>(body_str) {
                    if let Some(plat) = parsed_json
                        .pointer("/runtime/platform")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if is_health_route || runtime_platform.is_none() {
                            runtime_platform = Some(plat.to_string());
                        }
                    }
                    if let Some(reg) = parsed_json
                        .pointer("/runtime/region")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if is_health_route || runtime_region.is_none() {
                            runtime_region = Some(reg.to_string());
                        }
                    }
                    if let Some(db_ms) = parsed_json
                        .pointer("/checks/database/latencyMs")
                        .and_then(Value::as_f64)
                        .filter(|v| v.is_finite() && *v >= 0.0)
                    {
                        if is_health_route || db_health_latency_ms.is_none() {
                            db_health_latency_ms = Some(round3(db_ms));
                        }
                    }
                }
            }
        }

        let should_store_sample = match samples.get(&key) {
            None => true,
            Some(existing) => existing.body_utf8.is_none() && outcome.sample_body.is_some(),
        };
        if should_store_sample {
            let body_sha = outcome
                .sample_body
                .as_deref()
                .map(|b| sha256_hex(b.as_bytes()));
            samples.insert(
                key,
                EndpointResponseSample {
                    status: outcome.status,
                    body_utf8: outcome.sample_body,
                    body_sha256: body_sha,
                    body_bytes: outcome.bytes as usize,
                },
            );
        }
    }

    let wall_secs = wall_start.elapsed().as_secs_f64().max(0.001);
    let pid_cpu_after_secs = target_pid.and_then(sample_process_cpu_secs);
    let pid_rss_after_mb = target_pid.and_then(sample_process_rss_mb);
    let total_requests = all_latencies.len() as u64;
    let error_rate = if total_requests == 0 {
        0.0
    } else {
        ((total_errors as f64) / (total_requests as f64)).clamp(0.0, 1.0)
    };
    let (_, p50_ms, _, p95_ms, p99_ms, max_ms) = compute_latency_percentiles(&all_latencies);
    let throughput_rps = round2((total_requests as f64) / wall_secs);

    let aws_edge_detected = cloudfront_detected
        || has_aws_lambda_headers
        || http3_advertised
        || !edge_pops_set.is_empty()
        || cache_hits > 0
        || cache_misses > 0
        || runtime_platform.is_some()
        || runtime_region.is_some()
        || db_health_latency_ms.is_some();

    let aws_edge_metrics = if aws_edge_detected {
        indexed_latencies.sort_by_key(|(idx, _)| *idx);
        let first_req_ms = indexed_latencies.first().map(|(_, lat)| *lat);
        let warm_samples: Vec<f64> = if indexed_latencies.len() > 1 {
            indexed_latencies[1..].iter().map(|(_, lat)| *lat).collect()
        } else {
            all_latencies.clone()
        };
        let warm_p50_val = compute_latency_percentiles(&warm_samples).1;
        let warm_p50_ms = if !warm_samples.is_empty() {
            Some(warm_p50_val)
        } else {
            None
        };
        let cold_start_ms = warmup_cold_start_ms
            .or(first_req_ms)
            .filter(|&lat| lat.is_finite() && lat > warm_p50_val && lat > 0.0)
            .map(round3);
        let total_cache_events = cache_hits.saturating_add(cache_misses);
        let cache_hit_rate_pct = if total_cache_events > 0 {
            round2(((cache_hits as f64) / (total_cache_events as f64)) * 100.0)
        } else {
            0.0
        };
        Some(AwsEdgeTelemetry {
            cloudfront_detected,
            http3_advertised,
            edge_pops: edge_pops_set.into_iter().collect(),
            cache_hits,
            cache_misses,
            cache_hit_rate_pct,
            cold_start_ms,
            warm_p50_ms,
            runtime_platform,
            runtime_region,
            db_health_latency_ms,
        })
    } else {
        None
    };

    let mut endpoints = Vec::with_capacity(per_endpoint_latencies.len());
    for ((method, path), lats) in per_endpoint_latencies {
        let key = (method.clone(), path.clone());
        let req_count = lats.len() as u64;
        let errs = *per_endpoint_errors.get(&key).unwrap_or(&0);
        let codes = per_endpoint_codes.remove(&key).unwrap_or_default();
        let total_b = *per_endpoint_bytes.get(&key).unwrap_or(&0);
        let avg_bytes = total_b.checked_div(req_count).unwrap_or(0);
        let (min_ms, ep_p50, ep_p90, ep_p95, ep_p99, ep_max) = compute_latency_percentiles(&lats);
        let ep_rps = round2((req_count as f64) / wall_secs);
        let sample_status = samples.get(&key).and_then(|s| s.status);
        endpoints.push(EndpointLatencyStats {
            method,
            path,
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

    let sampled_rss_mb = match (pid_rss_before_mb, pid_rss_after_mb) {
        (Some(a), Some(b)) => round2(a.max(b)),
        (Some(a), None) => round2(a),
        (None, Some(b)) => round2(b),
        (None, None) => 0.0,
    };

    // When a live `target_pid` is provided and OS CPU-time sampling succeeds before and after
    // the workload window, measure actual CPU cores consumed (`cpu_delta_secs / wall_secs`).
    // Without PID/cgroup CPU sampling, `throughput_rps * avg_lat_s` (Little's Law) is strictly
    // an active-concurrency upper bound capped at `concurrency`, not true CPU utilization
    // (in-flight requests may spend most of their latency waiting on I/O, locks, or DB queries).
    let est_cores = match (pid_cpu_before_secs, pid_cpu_after_secs) {
        (Some(before), Some(after)) if after >= before => {
            round3(((after - before) / wall_secs).clamp(0.0, 256.0))
        }
        _ => {
            let avg_lat_s = (p50_ms / 1000.0).max(0.0001);
            round3((throughput_rps * avg_lat_s).clamp(0.0, concurrency as f64))
        }
    };

    let workload = WorkloadProfile {
        label: label.into(),
        origin: base,
        total_requests,
        total_errors,
        error_rate: round4(error_rate),
        p50_ms,
        p95_ms,
        p99_ms,
        max_ms,
        throughput_rps,
        peak_rss_mb: sampled_rss_mb,
        estimated_cpu_cores_used: est_cores,
        sql_queries_total: 0,
        endpoints,
        aws_edge_metrics,
        cpu_profile: None,
    };

    recorded_spans_indexed.sort_by_key(|(idx, _)| *idx);
    let recorded_spans = recorded_spans_indexed
        .into_iter()
        .map(|(_, span)| span)
        .collect();

    Ok(MeasuredWorkload {
        workload,
        samples,
        recorded_spans,
    })
}

/// Annotates `candidate.endpoints` (and matching `baseline.endpoints`) with A/B status
/// comparisons, `body_changed`, and concise structural `json_diff_summary`.
pub fn annotate_ab_endpoint_diffs(
    baseline: &mut WorkloadProfile,
    candidate: &mut WorkloadProfile,
    baseline_samples: &BTreeMap<(String, String), EndpointResponseSample>,
    candidate_samples: &BTreeMap<(String, String), EndpointResponseSample>,
) {
    let base_status_map: BTreeMap<(String, String), Option<u16>> = baseline
        .endpoints
        .iter()
        .map(|ep| {
            let k = (ep.method.clone(), ep.path.clone());
            let st = baseline_samples
                .get(&k)
                .and_then(|s| s.status)
                .or(ep.baseline_status)
                .or_else(|| ep.status_codes.keys().next().copied());
            (k, st)
        })
        .collect();

    for ep in &mut candidate.endpoints {
        let key = (ep.method.clone(), ep.path.clone());
        let base_st = base_status_map.get(&key).copied().flatten();
        let cand_st = candidate_samples
            .get(&key)
            .and_then(|s| s.status)
            .or(ep.candidate_status)
            .or_else(|| ep.status_codes.keys().next().copied());

        ep.baseline_status = base_st;
        ep.candidate_status = cand_st;

        match (baseline_samples.get(&key), candidate_samples.get(&key)) {
            (Some(b_samp), Some(c_samp)) => {
                let changed = b_samp.body_sha256 != c_samp.body_sha256 || base_st != cand_st;
                ep.body_changed = changed;
                if changed {
                    ep.json_diff_summary = Some(summarize_response_diff(b_samp, c_samp));
                }
            }
            (None, Some(c_samp)) => {
                ep.body_changed = true;
                ep.json_diff_summary = Some(format!(
                    "new candidate endpoint (status {}, {} B)",
                    c_samp
                        .status
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "err".to_string()),
                    c_samp.body_bytes
                ));
            }
            _ => {}
        }
    }

    for ep in &mut baseline.endpoints {
        let key = (ep.method.clone(), ep.path.clone());
        if let Some(c_samp) = candidate_samples.get(&key) {
            ep.candidate_status = c_samp.status;
        }
    }
}

fn summarize_response_diff(base: &EndpointResponseSample, cand: &EndpointResponseSample) -> String {
    let mut notes = Vec::new();
    if base.status != cand.status {
        notes.push(format!(
            "status {} -> {}",
            base.status
                .map(|s| s.to_string())
                .unwrap_or_else(|| "err".to_string()),
            cand.status
                .map(|s| s.to_string())
                .unwrap_or_else(|| "err".to_string())
        ));
    }

    if let (Some(b_txt), Some(c_txt)) = (base.body_utf8.as_deref(), cand.body_utf8.as_deref()) {
        if let (Ok(Value::Object(b_obj)), Ok(Value::Object(c_obj))) = (
            serde_json::from_str::<Value>(b_txt),
            serde_json::from_str::<Value>(c_txt),
        ) {
            let mut added = Vec::new();
            let mut removed = Vec::new();
            let mut changed = Vec::new();

            for (k, cv) in &c_obj {
                match b_obj.get(k) {
                    None => added.push(k.as_str()),
                    Some(bv) if bv != cv => changed.push(k.as_str()),
                    _ => {}
                }
            }
            for k in b_obj.keys() {
                if !c_obj.contains_key(k) {
                    removed.push(k.as_str());
                }
            }
            if !added.is_empty() {
                notes.push(format!("+keys[{}]", added.join(",")));
            }
            if !removed.is_empty() {
                notes.push(format!("-keys[{}]", removed.join(",")));
            }
            if !changed.is_empty() {
                notes.push(format!("~keys[{}]", changed.join(",")));
            }
        } else if base.body_sha256 != cand.body_sha256 {
            notes.push(format!(
                "body changed ({} B -> {} B)",
                base.body_bytes, cand.body_bytes
            ));
        }
    }

    if notes.is_empty() {
        "response payload differs".to_string()
    } else {
        notes.join("; ")
    }
}

// ---------------------------------------------------------------------------
// 3b. Target-Machine Sandbox Emulation (Constrained Compute & Memory Caps)
// ---------------------------------------------------------------------------

/// Concrete OS-constrained execution plan produced by [`build_constrained_command`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConstrainedCommandPlan {
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub preset_name: String,
    pub target_vcpus: f64,
    pub target_ram_mb: u64,
    pub enforcement_mode: String,
    pub enforced: bool,
}

/// Parses a named target preset (`serverless-fn-512`, `aws-fargate-nano`, `vercel-fn-512`,
/// `aws-t4g-nano`, `aws-t4g-micro`, `aws-t4g-small`, `aws-t4g-medium`) or custom
/// `"<vcpus>:<ram_mb>"` specification into `(canonical_preset_name, target_vcpus, target_ram_mb)`.
pub fn parse_emulated_target_preset(spec: &str) -> Result<(String, f64, u64), TelemetryError> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(TelemetryError::InvalidInput(
            "emulated target spec must not be empty".to_string(),
        ));
    }

    match trimmed.to_ascii_lowercase().as_str() {
        "serverless-fn-512" => Ok(("serverless-fn-512".to_string(), 0.5, 512)),
        "aws-fargate-nano" => Ok(("aws-fargate-nano".to_string(), 0.5, 512)),
        "vercel-fn-512" => Ok(("vercel-fn-512".to_string(), 0.5, 512)),
        "aws-t4g-nano" => Ok(("aws-t4g-nano".to_string(), 0.5, 512)),
        "aws-t4g-micro" => Ok(("aws-t4g-micro".to_string(), 1.0, 1024)),
        "aws-t4g-small" => Ok(("aws-t4g-small".to_string(), 2.0, 2048)),
        "aws-t4g-medium" => Ok(("aws-t4g-medium".to_string(), 2.0, 4096)),
        "aws-lambda-arm64-512" => Ok(("aws-lambda-arm64-512".to_string(), 0.5, 512)),
        "aws-lambda-arm64-1024" => Ok(("aws-lambda-arm64-1024".to_string(), 1.0, 1024)),
        _ => {
            if let Some((vcpu_str, ram_str)) = trimmed.split_once(':') {
                let vcpus: f64 = vcpu_str.trim().parse().map_err(|_| {
                    TelemetryError::InvalidInput(format!(
                        "invalid vCPU count `{}` in emulated target `{trimmed}`",
                        vcpu_str.trim()
                    ))
                })?;
                let ram_mb: u64 = ram_str.trim().parse().map_err(|_| {
                    TelemetryError::InvalidInput(format!(
                        "invalid RAM MiB `{}` in emulated target `{trimmed}`",
                        ram_str.trim()
                    ))
                })?;
                if !vcpus.is_finite() || vcpus <= 0.0 || vcpus > 128.0 {
                    return Err(TelemetryError::InvalidInput(format!(
                        "emulated target vCPUs must be finite and in (0, 128], got {vcpus}"
                    )));
                }
                if !(64..=524_288).contains(&ram_mb) {
                    return Err(TelemetryError::InvalidInput(format!(
                        "emulated target RAM must be between 64 and 524288 MiB, got {ram_mb}"
                    )));
                }
                let canonical = format!("custom-{vcpus:.2}vcpu-{ram_mb}mb");
                Ok((canonical, round2(vcpus), ram_mb))
            } else {
                Err(TelemetryError::InvalidInput(format!(
                    "unknown emulated target `{trimmed}`; expected one of: serverless-fn-512, \
                     aws-fargate-nano, vercel-fn-512, aws-t4g-nano, aws-t4g-micro, aws-t4g-small, \
                     aws-t4g-medium, aws-lambda-arm64-512, aws-lambda-arm64-1024, or <vcpus>:<ram_mb>"
                )))
            }
        }
    }
}

/// Builds an [`EmulatedTargetSpec`] recording the target compute/memory envelope, enforcement
/// mechanism, measured runtime memory utilization %, and OOM safety margin.
pub fn build_emulated_target_spec(
    preset_spec: &str,
    enforcement_mode: Option<&str>,
    measured_peak_rss_mb: f64,
) -> Result<EmulatedTargetSpec, TelemetryError> {
    let (preset_name, target_vcpus, target_ram_mb) = parse_emulated_target_preset(preset_spec)?;

    let mode = enforcement_mode
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(default_emulation_enforcement_mode);

    let enforced = matches!(
        mode.to_ascii_lowercase().as_str(),
        "linux-cgroup-v2" | "lima-vm-cgroup-v2"
    );
    let rss_mb = sanitize_nonneg(measured_peak_rss_mb);
    let memory_utilization_pct = round2((rss_mb / (target_ram_mb as f64)) * 100.0);
    let oom_safe = memory_utilization_pct <= 85.0;

    let notes = match mode.as_str() {
        "linux-cgroup-v2" => format!(
            "Hard Linux cgroup v2 CPUQuota ({:.0}%) and MemoryMax ({}M) enforced via systemd-run.",
            (target_vcpus * 100.0).round().max(10.0),
            target_ram_mb
        ),
        "lima-vm-cgroup-v2" => format!(
            "Hard Linux cgroup v2 CPUQuota ({:.0}%) and MemoryMax ({}M) enforced inside Lima VM.",
            (target_vcpus * 100.0).round().max(10.0),
            target_ram_mb
        ),
        "process-heap-and-thread-cap" => format!(
            "Advisory runtime heap and worker-thread env hints applied (NODE_OPTIONS, \
             UV_THREADPOOL_SIZE, GOMAXPROCS, TOKIO_WORKER_THREADS) for {:.2} vCPU / {} MiB target; \
             not OS-enforced (native/Python binaries ignore env hints) — pass --lima-vm on macOS \
             or run on Linux with systemd-run for hard kernel cgroup v2 enforcement.",
            target_vcpus, target_ram_mb
        ),
        "host-unconstrained" => format!(
            "Target budget {:.2} vCPU / {} MiB evaluated without OS cgroup throttling; latency \
             and capacity calibrated via host compute index.",
            target_vcpus, target_ram_mb
        ),
        other => format!(
            "Evaluated against {:.2} vCPU / {} MiB target envelope using `{other}` mode.",
            target_vcpus, target_ram_mb
        ),
    };

    Ok(EmulatedTargetSpec {
        preset_name,
        target_vcpus,
        target_ram_mb,
        enforcement_mode: mode,
        enforced,
        oom_safe,
        memory_utilization_pct,
        notes,
    })
}

fn default_emulation_enforcement_mode() -> String {
    if cfg!(target_os = "linux") && has_systemd_run_on_host() {
        "linux-cgroup-v2".to_string()
    } else {
        "process-heap-and-thread-cap".to_string()
    }
}

fn has_systemd_run_on_host() -> bool {
    Command::new("systemd-run")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Builds a resource-constrained wrapper command for executing `command_argv` inside the
/// requested target CPU and memory resource envelope.
///
/// - When `lima_vm` is supplied: wraps with `limactl shell <vm> -- systemd-run --user --scope --quiet -p CPUQuota=<pct>% -p MemoryMax=<ram>M -- <cmd...>` (`enforced = true`).
/// - On Linux with `systemd-run`: wraps with `systemd-run --user --scope --quiet -p CPUQuota=<pct>% -p MemoryMax=<ram>M -- <cmd...>` (`enforced = true`).
/// - On macOS native (or Linux without `systemd-run`): injects best-effort advisory runtime
///   env hints (`NODE_OPTIONS=--max-old-space-size=<heap_mb>`, `UV_THREADPOOL_SIZE`, `GOMAXPROCS`,
///   `TOKIO_WORKER_THREADS`) with `enforcement_mode = "process-heap-and-thread-cap"` and
///   `enforced = false` (native/Python binaries ignore these hints).
pub fn build_constrained_command(
    preset_spec: &str,
    command_argv: &[String],
    lima_vm: Option<&str>,
) -> Result<ConstrainedCommandPlan, TelemetryError> {
    let has_systemd = cfg!(target_os = "linux") && has_systemd_run_on_host();
    build_constrained_command_for_platform(
        preset_spec,
        command_argv,
        lima_vm,
        std::env::consts::OS,
        has_systemd,
    )
}

pub(crate) fn build_constrained_command_for_platform(
    preset_spec: &str,
    command_argv: &[String],
    lima_vm: Option<&str>,
    target_os: &str,
    has_systemd_run: bool,
) -> Result<ConstrainedCommandPlan, TelemetryError> {
    if command_argv.is_empty() || command_argv[0].trim().is_empty() {
        return Err(TelemetryError::InvalidInput(
            "command_argv must contain at least a program name".to_string(),
        ));
    }

    let (preset_name, target_vcpus, target_ram_mb) = parse_emulated_target_preset(preset_spec)?;
    let cpu_quota_pct = ((target_vcpus * 100.0).round() as u64).max(10);
    let threads = (target_vcpus.ceil() as u32).max(1);
    let heap_mb = ((target_ram_mb as f64) * 0.75).floor().max(64.0) as u64;

    let mut env = BTreeMap::new();
    env.insert(
        "NODE_OPTIONS".to_string(),
        format!("--max-old-space-size={heap_mb}"),
    );
    env.insert("UV_THREADPOOL_SIZE".to_string(), threads.to_string());
    env.insert("GOMAXPROCS".to_string(), threads.to_string());
    env.insert("TOKIO_WORKER_THREADS".to_string(), threads.to_string());

    if let Some(vm) = lima_vm.map(str::trim).filter(|s| !s.is_empty()) {
        if vm.len() > 64
            || vm.starts_with('-')
            || !vm
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(TelemetryError::InvalidInput(format!(
                "invalid Lima VM name `{vm}`: expected [A-Za-z0-9._-] not starting with '-'"
            )));
        }
        let mut args = vec![
            "shell".to_string(),
            vm.to_string(),
            "--".to_string(),
            "systemd-run".to_string(),
            "--user".to_string(),
            "--scope".to_string(),
            "--quiet".to_string(),
            "-p".to_string(),
            format!("CPUQuota={cpu_quota_pct}%"),
            "-p".to_string(),
            format!("MemoryMax={target_ram_mb}M"),
            "--".to_string(),
        ];
        args.extend(command_argv.iter().cloned());
        return Ok(ConstrainedCommandPlan {
            program: "limactl".to_string(),
            args,
            env,
            preset_name,
            target_vcpus,
            target_ram_mb,
            enforcement_mode: "lima-vm-cgroup-v2".to_string(),
            enforced: true,
        });
    }

    if target_os == "linux" && has_systemd_run {
        let mut args = vec![
            "--user".to_string(),
            "--scope".to_string(),
            "--quiet".to_string(),
            "-p".to_string(),
            format!("CPUQuota={cpu_quota_pct}%"),
            "-p".to_string(),
            format!("MemoryMax={target_ram_mb}M"),
            "--".to_string(),
        ];
        args.extend(command_argv.iter().cloned());
        return Ok(ConstrainedCommandPlan {
            program: "systemd-run".to_string(),
            args,
            env,
            preset_name,
            target_vcpus,
            target_ram_mb,
            enforcement_mode: "linux-cgroup-v2".to_string(),
            enforced: true,
        });
    }

    Ok(ConstrainedCommandPlan {
        program: command_argv[0].clone(),
        args: command_argv[1..].to_vec(),
        env,
        preset_name,
        target_vcpus,
        target_ram_mb,
        enforcement_mode: "process-heap-and-thread-cap".to_string(),
        // Runtime env hints (NODE_OPTIONS, GOMAXPROCS, UV_THREADPOOL_SIZE, TOKIO_WORKER_THREADS)
        // are best-effort advisory caps, not OS-enforced CPU/RAM cgroups (native/Python binaries
        // ignore them). Only `lima-vm-cgroup-v2` and `linux-cgroup-v2` set `enforced: true`.
        enforced: false,
    })
}

// ---------------------------------------------------------------------------
// 4. Traffic-Tier Machine Sizing & A/B Comparison Delta
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct ComputeSku {
    name: &'static str,
    vcpus: u32,
    ram_gib: f64,
    base_rps_cap: f64,
}

/// ARM64 serverless and Graviton compute SKUs ordered by ascending vCPU and RAM capacity.
const COMPUTE_SKUS: &[ComputeSku] = &[
    ComputeSku {
        name: "lambda-arm64-512m",
        vcpus: 1,
        ram_gib: 0.5,
        base_rps_cap: 180.0,
    },
    ComputeSku {
        name: "t4g.nano-spot",
        vcpus: 2,
        ram_gib: 0.5,
        base_rps_cap: 260.0,
    },
    ComputeSku {
        name: "t4g.micro-spot",
        vcpus: 2,
        ram_gib: 1.0,
        base_rps_cap: 420.0,
    },
    ComputeSku {
        name: "t4g.small-spot",
        vcpus: 2,
        ram_gib: 2.0,
        base_rps_cap: 620.0,
    },
    ComputeSku {
        name: "t4g.medium-spot",
        vcpus: 2,
        ram_gib: 4.0,
        base_rps_cap: 820.0,
    },
    ComputeSku {
        name: "c7g.large-spot",
        vcpus: 2,
        ram_gib: 4.0,
        base_rps_cap: 1200.0,
    },
    ComputeSku {
        name: "m7g.large-spot",
        vcpus: 2,
        ram_gib: 8.0,
        base_rps_cap: 1150.0,
    },
    ComputeSku {
        name: "c7g.xlarge-spot",
        vcpus: 4,
        ram_gib: 8.0,
        base_rps_cap: 2200.0,
    },
    ComputeSku {
        name: "m7g.xlarge-spot",
        vcpus: 4,
        ram_gib: 16.0,
        base_rps_cap: 2100.0,
    },
];

#[derive(Debug, Clone, Copy)]
struct DatabaseSku {
    name: &'static str,
}

/// PostgreSQL storage and Graviton instance classes across ascending traffic tiers.
const DATABASE_SKUS: &[DatabaseSku] = &[
    DatabaseSku {
        name: "pg-nano-ebs",
    },
    DatabaseSku {
        name: "pg-micro-ebs",
    },
    DatabaseSku {
        name: "db.t4g.micro-ri",
    },
    DatabaseSku {
        name: "db.t4g.small-ri",
    },
    DatabaseSku {
        name: "db.t4g.medium-ri",
    },
    DatabaseSku {
        name: "db.m7g.large-ri",
    },
];

#[derive(Debug, Clone, Copy)]
struct CiRunnerSku {
    name: &'static str,
    power_index: f64,
}

const CI_RUNNER_SKUS: &[CiRunnerSku] = &[
    CiRunnerSku {
        name: "arm64-2vcpu",
        power_index: 0.50,
    },
    CiRunnerSku {
        name: "arm64-4vcpu",
        power_index: 1.00,
    },
    CiRunnerSku {
        name: "arm64-8vcpu",
        power_index: 1.90,
    },
    CiRunnerSku {
        name: "arm64-16vcpu",
        power_index: 3.50,
    },
];

#[derive(Debug, Clone, Copy)]
struct TrafficTierSpec {
    name: &'static str,
    target_rpm: u64,
    min_replicas: u32,
    min_compute_idx: usize,
    min_db_idx: usize,
    min_ci_idx: usize,
}

const TRAFFIC_TIERS: &[TrafficTierSpec] = &[
    TrafficTierSpec {
        name: "Dev / Preview",
        target_rpm: 300,
        min_replicas: 1,
        min_compute_idx: 0, // lambda-arm64-512m
        min_db_idx: 0,      // pg-nano-ebs
        min_ci_idx: 0,      // arm64-2vcpu
    },
    TrafficTierSpec {
        name: "Staging",
        target_rpm: 1_500,
        min_replicas: 1,
        min_compute_idx: 1, // t4g.nano-spot
        min_db_idx: 1,      // pg-micro-ebs
        min_ci_idx: 1,      // arm64-4vcpu
    },
    TrafficTierSpec {
        name: "Production 1x",
        target_rpm: 6_000,
        min_replicas: 2,
        min_compute_idx: 2, // t4g.micro-spot (2x HA)
        min_db_idx: 2,      // db.t4g.micro-ri
        min_ci_idx: 1,      // arm64-4vcpu
    },
    TrafficTierSpec {
        name: "Peak 5x",
        target_rpm: 30_000,
        min_replicas: 3,
        min_compute_idx: 3, // t4g.small-spot (3x HA)
        min_db_idx: 3,      // db.t4g.small-ri
        min_ci_idx: 2,      // arm64-8vcpu
    },
];

#[derive(Debug, Clone)]
struct SizedTier {
    compute_idx: usize,
    replicas: u32,
    db_idx: usize,
    ci_idx: usize,
    projected_ci_build_secs: f64,
    projected_p99_ms: f64,
    headroom_pct: f64,
}

fn size_all_tiers_for_workload(
    hw: &HostHardwareProfile,
    build: Option<&BuildTimingReport>,
    wl: &WorkloadProfile,
) -> Vec<SizedTier> {
    let hw_power = sanitize_nonneg(hw.compute_power_index).clamp(0.10, 64.0);
    // Size production servers strictly from RUNTIME workload RSS — never CI build RSS
    // (e.g., `next build` peaking at 1.6 GiB must not over-provision a ~197 MiB Node server).
    let runtime_rss_mb = sanitize_nonneg(wl.peak_rss_mb);
    let required_ram_gib = if runtime_rss_mb <= 0.0 {
        0.5
    } else {
        ((runtime_rss_mb * 1.45) / 1024.0).clamp(0.35, 64.0)
    };

    let measured_rps = sanitize_nonneg(wl.throughput_rps);
    let measured_p99 = sanitize_nonneg(wl.p99_ms);
    let measured_cores = sanitize_nonneg(wl.estimated_cpu_cores_used).clamp(0.10, 64.0);

    // Effective per-vCPU RPS normalized to a 1-vCPU AWS Graviton baseline using the host's
    // single-core speed factor (not the full 14/16-core multi-core workstation index, which
    // would falsely penalize single-process Node/web servers by 4-5x).
    let single_core_ratio =
        (hw_power / ((hw.physical_cores.max(1) as f64) / 4.0).max(0.5)).clamp(0.50, 2.00);
    let single_vcpu_rps = if measured_rps > 0.5 {
        let norm_rps = measured_rps / (single_core_ratio * measured_cores.clamp(1.0, 4.0).sqrt());
        norm_rps.clamp(30.0, 2000.0)
    } else if measured_p99 > 0.5 {
        (1000.0 / measured_p99).clamp(30.0, 1000.0)
    } else {
        250.0
    };

    let sql_per_req = if wl.total_requests > 0 {
        (wl.sql_queries_total as f64) / (wl.total_requests as f64)
    } else {
        0.0
    };
    let db_bump = if sql_per_req >= 12.0 {
        2usize
    } else if sql_per_req >= 4.0 {
        1usize
    } else {
        0usize
    };

    // Local build duration normalized to a 1.0-power arm64-4vcpu CI runner.
    let local_build_secs = build
        .map(|b| (b.duration_ms as f64) / 1000.0)
        .filter(|s| s.is_finite() && *s > 0.0)
        .unwrap_or(25.0);
    let build_bump = if local_build_secs * hw_power > 240.0 {
        1usize
    } else {
        0usize
    };

    let mut out: Vec<SizedTier> = Vec::with_capacity(TRAFFIC_TIERS.len());

    for tier in TRAFFIC_TIERS {
        let target_rps = (tier.target_rpm as f64) / 60.0;
        let required_rps_with_headroom = target_rps * 1.45;

        // Start from at least the tier's minimum SKU and the previous tier's SKU for monotonicity.
        let prev_compute_idx = out.last().map(|p| p.compute_idx).unwrap_or(0);
        let mut compute_idx = tier.min_compute_idx.max(prev_compute_idx);
        while compute_idx + 1 < COMPUTE_SKUS.len()
            && COMPUTE_SKUS[compute_idx].ram_gib < required_ram_gib
        {
            compute_idx += 1;
        }

        let sku = COMPUTE_SKUS[compute_idx];
        let per_replica_rps = ((sku.vcpus as f64) * single_vcpu_rps)
            .min(sku.base_rps_cap * 1.5)
            .max(10.0);

        let needed_replicas = (required_rps_with_headroom / per_replica_rps).ceil() as u32;
        let prev_replicas = out.last().map(|p| p.replicas).unwrap_or(1);
        let prev_total_vcpus = out
            .last()
            .map(|p| COMPUTE_SKUS[p.compute_idx].vcpus.saturating_mul(p.replicas))
            .unwrap_or(0);

        let mut replicas = needed_replicas
            .max(tier.min_replicas)
            .max(prev_replicas)
            .min(64);
        // Ensure total vCPU capacity is non-decreasing across tiers.
        while sku.vcpus.saturating_mul(replicas) < prev_total_vcpus && replicas < 64 {
            replicas += 1;
        }

        let total_cap_rps = per_replica_rps * (replicas as f64);
        let headroom_pct = if total_cap_rps > 0.0 {
            (((total_cap_rps - target_rps) / total_cap_rps) * 100.0).clamp(5.0, 99.0)
        } else {
            25.0
        };

        let prev_db_idx = out.last().map(|p| p.db_idx).unwrap_or(0);
        let db_idx = (tier.min_db_idx + db_bump)
            .max(prev_db_idx)
            .min(DATABASE_SKUS.len() - 1);

        let prev_ci_idx = out.last().map(|p| p.ci_idx).unwrap_or(0);
        let ci_idx = (tier.min_ci_idx + build_bump)
            .max(prev_ci_idx)
            .min(CI_RUNNER_SKUS.len() - 1);
        let ci_sku = CI_RUNNER_SKUS[ci_idx];

        let projected_ci_build_secs =
            round2(((local_build_secs * hw_power) / ci_sku.power_index).clamp(1.0, 86_400.0));

        // Project p99 latency under tier load using hardware normalization and queue utilization.
        let utilization = (target_rps / total_cap_rps.max(1.0)).clamp(0.05, 0.92);
        let hw_lat_ratio = (hw_power / (sku.vcpus as f64 / 4.0).max(0.25)).clamp(0.5, 2.5);
        let queue_factor = 1.0 / (1.0 - utilization * 0.65);
        let base_p99 = if measured_p99 > 0.0 {
            measured_p99
        } else {
            12.0
        };
        let projected_p99_ms =
            round2((base_p99 * hw_lat_ratio * queue_factor).clamp(0.5, 60_000.0));

        out.push(SizedTier {
            compute_idx,
            replicas,
            db_idx,
            ci_idx,
            projected_ci_build_secs,
            projected_p99_ms,
            headroom_pct: round2(headroom_pct),
        });
    }

    out
}

/// Computes the exact baseline-vs-candidate [`FeatureComparisonDelta`] and 4 hardware-normalized
/// [`TrafficTierRecommendation`] machine-sizing tiers (`Dev / Preview`, `Staging`,
/// `Production 1x`, `Peak 5x`).
///
/// Guarantees:
/// - All numeric fields are strictly finite (zero `NaN` or `Inf`).
/// - Tier target RPM (`target_rpm`) is strictly increasing and total compute capacity
///   (`compute_vcpus * replicas`) is monotonically non-decreasing across ascending tiers.
pub fn compute_feature_comparison_and_recommendations(
    hw: &HostHardwareProfile,
    baseline_build: Option<&BuildTimingReport>,
    candidate_build: Option<&BuildTimingReport>,
    baseline_wl: &WorkloadProfile,
    candidate_wl: &WorkloadProfile,
    ci_steps: &[CiStepReport],
    fork_latency_ms: Option<u64>,
) -> (FeatureComparisonDelta, Vec<TrafficTierRecommendation>) {
    let cand_tiers = size_all_tiers_for_workload(hw, candidate_build, candidate_wl);

    let mut recommendations = Vec::with_capacity(TRAFFIC_TIERS.len());
    for (idx, spec) in TRAFFIC_TIERS.iter().enumerate() {
        let c = &cand_tiers[idx];
        let sku = COMPUTE_SKUS[c.compute_idx];
        let db_sku = DATABASE_SKUS[c.db_idx];
        let ci_sku = CI_RUNNER_SKUS[c.ci_idx];

        let ram_label = if (sku.ram_gib.fract()).abs() < 1e-6 {
            format!("{:.0} GiB", sku.ram_gib)
        } else {
            format!("{:.1} GiB", sku.ram_gib)
        };
        let total_vcpus = sku.vcpus.saturating_mul(c.replicas);
        let rationale = format!(
            "{}x {} ({} vCPU total, {} RAM/replica) + {} sized for {} RPM from runtime RSS {:.0} MB ({:.1} ms measured p99, {:.1} ms projected p99, {:.0}% headroom).",
            c.replicas,
            sku.name,
            total_vcpus,
            ram_label,
            db_sku.name,
            spec.target_rpm,
            sanitize_nonneg(candidate_wl.peak_rss_mb),
            sanitize_nonneg(candidate_wl.p99_ms),
            c.projected_p99_ms,
            c.headroom_pct,
        );

        recommendations.push(TrafficTierRecommendation {
            tier_name: spec.name.to_string(),
            target_rpm: spec.target_rpm,
            compute_instance: sku.name.to_string(),
            compute_vcpus: sku.vcpus,
            compute_ram_gib: sku.ram_gib,
            replicas: c.replicas,
            database_instance: db_sku.name.to_string(),
            ci_runner_class: ci_sku.name.to_string(),
            projected_ci_build_secs: c.projected_ci_build_secs,
            projected_p99_ms: c.projected_p99_ms,
            headroom_pct: c.headroom_pct,
            rationale,
        });
    }

    let base_p50 = sanitize_nonneg(baseline_wl.p50_ms);
    let cand_p50 = sanitize_nonneg(candidate_wl.p50_ms);
    let base_p95 = sanitize_nonneg(baseline_wl.p95_ms);
    let cand_p95 = sanitize_nonneg(candidate_wl.p95_ms);
    let base_p99 = sanitize_nonneg(baseline_wl.p99_ms);
    let cand_p99 = sanitize_nonneg(candidate_wl.p99_ms);

    let p50_delta_ms = round3(cand_p50 - base_p50);
    let p95_delta_ms = round3(cand_p95 - base_p95);
    let p99_delta_ms = round3(cand_p99 - base_p99);
    let p99_delta_pct = safe_pct_delta(base_p99, cand_p99);
    let rps_delta_pct = safe_pct_delta(baseline_wl.throughput_rps, candidate_wl.throughput_rps);

    let base_err = sanitize_nonneg(baseline_wl.error_rate).clamp(0.0, 1.0);
    let cand_err = sanitize_nonneg(candidate_wl.error_rate).clamp(0.0, 1.0);
    let error_rate_delta = round4(cand_err - base_err);

    let (build_duration_delta_ms, build_duration_delta_pct) =
        match (baseline_build, candidate_build) {
            (Some(bb), Some(cb)) => {
                let b_ms = bb.duration_ms as i64;
                let c_ms = cb.duration_ms as i64;
                (
                    c_ms.saturating_sub(b_ms),
                    safe_pct_delta(bb.duration_ms as f64, cb.duration_ms as f64),
                )
            }
            _ => (0, 0.0),
        };

    let base_rss = if sanitize_nonneg(baseline_wl.peak_rss_mb) > 0.0 {
        sanitize_nonneg(baseline_wl.peak_rss_mb)
    } else {
        baseline_build
            .map(|b| sanitize_nonneg(b.peak_rss_mb))
            .unwrap_or(0.0)
    };
    let cand_rss = if sanitize_nonneg(candidate_wl.peak_rss_mb) > 0.0 {
        sanitize_nonneg(candidate_wl.peak_rss_mb)
    } else {
        candidate_build
            .map(|b| sanitize_nonneg(b.peak_rss_mb))
            .unwrap_or(0.0)
    };
    let peak_rss_delta_mb = round2(cand_rss - base_rss);

    let sql_queries_delta = (candidate_wl.sql_queries_total as i64)
        .saturating_sub(baseline_wl.sql_queries_total as i64);

    let base_eps: BTreeMap<(&str, &str), &EndpointLatencyStats> = baseline_wl
        .endpoints
        .iter()
        .map(|ep| ((ep.method.as_str(), ep.path.as_str()), ep))
        .collect();

    let mut endpoints_added = 0u32;
    let mut endpoints_changed = 0u32;
    let mut endpoints_regressed = 0u32;

    for ep in &candidate_wl.endpoints {
        match base_eps.get(&(ep.method.as_str(), ep.path.as_str())) {
            None => {
                endpoints_added = endpoints_added.saturating_add(1);
                if ep.errors > 0 {
                    endpoints_regressed = endpoints_regressed.saturating_add(1);
                }
            }
            Some(base_ep) => {
                let newly_added_from_404 = matches!(
                    (ep.baseline_status, ep.candidate_status),
                    (Some(404), Some(c)) if (200..400).contains(&c)
                );
                if newly_added_from_404 {
                    endpoints_added = endpoints_added.saturating_add(1);
                } else if ep.body_changed || ep.baseline_status != ep.candidate_status {
                    endpoints_changed = endpoints_changed.saturating_add(1);
                }
                let status_regressed = matches!(
                    (ep.baseline_status, ep.candidate_status),
                    (Some(b), Some(c)) if b < 500 && c >= 500
                );
                let error_regressed = ep.errors > base_ep.errors
                    && ep.requests > 0
                    && ((ep.errors as f64) / (ep.requests as f64)) > 0.02;
                let lat_regressed = sanitize_nonneg(ep.p99_ms)
                    > sanitize_nonneg(base_ep.p99_ms) * 1.50
                    && (sanitize_nonneg(ep.p99_ms) - sanitize_nonneg(base_ep.p99_ms)) > 25.0;
                if status_regressed || error_regressed || lat_regressed {
                    endpoints_regressed = endpoints_regressed.saturating_add(1);
                }
            }
        }
    }

    let build_failed = candidate_build.is_some_and(|b| !b.succeeded);
    let ci_failed = ci_steps
        .iter()
        .any(|s| s.status.eq_ignore_ascii_case("failed"));

    let verdict = if build_failed
        || ci_failed
        || error_rate_delta > 0.02
        || (p99_delta_pct > 50.0 && p99_delta_ms > 25.0)
        || endpoints_regressed > 0
    {
        "blocked_regression".to_string()
    } else if (p99_delta_pct > 15.0 && p99_delta_ms > 5.0)
        || (build_duration_delta_pct > 25.0 && build_duration_delta_ms > 500)
        || peak_rss_delta_mb > 64.0
        || error_rate_delta > 0.001
    {
        "review_perf".to_string()
    } else {
        "ship_ready".to_string()
    };

    let prod_sizing_note = recommendations
        .iter()
        .find(|r| r.tier_name == "Production 1x")
        .map(|r| {
            format!(
                ", Prod 1x {}x {} ({} vCPU, {} DB, {:.0}% headroom)",
                r.replicas,
                r.compute_instance,
                r.compute_vcpus.saturating_mul(r.replicas),
                r.database_instance,
                r.headroom_pct,
            )
        })
        .unwrap_or_default();
    let fork_note = fork_latency_ms
        .map(|ms| format!(", CoW fork {ms}ms"))
        .unwrap_or_default();
    let summary = format!(
        "Verdict `{verdict}`: p99 {:+.2}ms ({:+.1}%), RPS {:+.1}%, err {:+.2}pp, RSS {:+.1}MB{prod_sizing_note}{fork_note}.",
        p99_delta_ms,
        p99_delta_pct,
        rps_delta_pct,
        error_rate_delta * 100.0,
        peak_rss_delta_mb,
    );

    let mut failure_reasons: Vec<String> = Vec::new();
    if build_failed {
        if let Some(b) = candidate_build {
            failure_reasons.push(format!(
                "Build failed (exit {}): `{}` ({}ms)",
                b.exit_code, b.command, b.duration_ms
            ));
        }
    }
    for step in ci_steps {
        if step.status.eq_ignore_ascii_case("failed") {
            let detail = step
                .detail
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|d| format!(" — {d}"))
                .unwrap_or_default();
            failure_reasons.push(format!(
                "Check `{}` failed ({}ms){detail}",
                step.name, step.duration_ms
            ));
        }
    }
    if error_rate_delta > 0.02 {
        failure_reasons.push(format!(
            "Error rate increased by {:+.2}pp ({} -> {} errors)",
            error_rate_delta * 100.0,
            baseline_wl.total_errors,
            candidate_wl.total_errors
        ));
    } else if error_rate_delta > 0.001 {
        failure_reasons.push(format!(
            "Error rate nudged up by {:+.2}pp ({} -> {} errors)",
            error_rate_delta * 100.0,
            baseline_wl.total_errors,
            candidate_wl.total_errors
        ));
    }
    if p99_delta_pct > 50.0 && p99_delta_ms > 25.0 {
        failure_reasons.push(format!(
            "p99 latency regressed by {:+.1}ms ({:+.1}%): {:.1}ms -> {:.1}ms",
            p99_delta_ms, p99_delta_pct, baseline_wl.p99_ms, candidate_wl.p99_ms
        ));
    } else if p99_delta_pct > 15.0 && p99_delta_ms > 5.0 {
        failure_reasons.push(format!(
            "p99 latency slowed by {:+.1}ms ({:+.1}%): {:.1}ms -> {:.1}ms",
            p99_delta_ms, p99_delta_pct, baseline_wl.p99_ms, candidate_wl.p99_ms
        ));
    }
    if endpoints_regressed > 0 {
        failure_reasons.push(format!(
            "{endpoints_regressed} HTTP route(s) regressed in status, errors, or latency"
        ));
    }
    if peak_rss_delta_mb > 64.0 {
        failure_reasons.push(format!(
            "Peak memory increased by {:+.1}MB ({:.1}MB -> {:.1}MB)",
            peak_rss_delta_mb, baseline_wl.peak_rss_mb, candidate_wl.peak_rss_mb
        ));
    }

    let delta = FeatureComparisonDelta {
        p50_delta_ms,
        p95_delta_ms,
        p99_delta_ms,
        p99_delta_pct,
        rps_delta_pct,
        error_rate_delta,
        build_duration_delta_ms,
        build_duration_delta_pct,
        peak_rss_delta_mb,
        sql_queries_delta,
        endpoints_added,
        endpoints_changed,
        endpoints_regressed,
        verdict,
        summary,
        failure_reasons,
    };

    (delta, recommendations)
}

/// Reconciles a latency-only `blocked_regression` verdict with paired `A-B-B-A` statistical
/// confidence (`StatisticalComparisonReport`).
///
/// When every correctness check passed (build succeeded, all CI steps passed, no error-rate
/// jump, and zero HTTP 5xx/error endpoint regressions) AND at least 2 paired `A-B-B-A`
/// quartets prove the raw p99 shift falls within host noise (`sprt_decision != "reject_regression"`,
/// zero statistically regressed or N+1 endpoints, both p50 & p95 confidence intervals span zero,
/// and Mann–Whitney `p > 0.05`), downgrades the false-positive latency block to `ship_ready`
/// (on `accept_clean`) or non-blocking `review_perf` so noisy CI runners do not falsely block
/// clean PRs while real regressions remain blocked.
pub fn reconcile_verdict_with_statistical_confidence(profile: &mut FeatureComparisonProfile) {
    if profile.delta.verdict != "blocked_regression" {
        return;
    }
    let Some(stats) = profile.statistical_comparison.as_ref() else {
        return;
    };
    if stats.abba_quartets_completed < 2 {
        return;
    }

    let build_failed = profile
        .candidate_build
        .as_ref()
        .is_some_and(|b| !b.succeeded);
    let ci_failed = profile
        .ci_steps
        .iter()
        .any(|s| s.status.eq_ignore_ascii_case("failed"));
    if build_failed || ci_failed || profile.delta.error_rate_delta > 0.02 {
        return;
    }

    let base_eps: BTreeMap<(&str, &str), &EndpointLatencyStats> = profile
        .baseline_workload
        .endpoints
        .iter()
        .map(|ep| ((ep.method.as_str(), ep.path.as_str()), ep))
        .collect();
    let mut non_latency_ep_regressions = 0u32;
    for ep in &profile.candidate_workload.endpoints {
        match base_eps.get(&(ep.method.as_str(), ep.path.as_str())) {
            None => {
                if ep.errors > 0 {
                    non_latency_ep_regressions = non_latency_ep_regressions.saturating_add(1);
                }
            }
            Some(base_ep) => {
                let status_regressed = matches!(
                    (ep.baseline_status, ep.candidate_status),
                    (Some(b), Some(c)) if b < 500 && c >= 500
                );
                let error_regressed = ep.errors > base_ep.errors
                    && ep.requests > 0
                    && ((ep.errors as f64) / (ep.requests as f64)) > 0.02;
                if status_regressed || error_regressed {
                    non_latency_ep_regressions = non_latency_ep_regressions.saturating_add(1);
                }
            }
        }
    }
    if non_latency_ep_regressions > 0 {
        return;
    }

    let within_noise_floor = stats.sprt_decision != "reject_regression"
        && stats.n_plus_one_endpoints.is_empty()
        && !stats
            .endpoints
            .iter()
            .any(|e| e.statistically_regressed || e.n_plus_one_detected)
        && stats.p50_ci_low_ms <= 0.0
        && stats.p95_ci_low_ms <= 0.0
        && stats.mann_whitney_p_value > 0.05;
    if !within_noise_floor {
        return;
    }

    let new_verdict = if stats.sprt_decision == "accept_clean"
        && profile.delta.peak_rss_delta_mb <= 64.0
        && profile.delta.error_rate_delta <= 0.001
        && !(profile.delta.build_duration_delta_pct > 25.0
            && profile.delta.build_duration_delta_ms > 500)
    {
        "ship_ready"
    } else {
        "review_perf"
    };

    profile.delta.verdict = new_verdict.to_string();
    profile.delta.endpoints_regressed = 0;
    profile.delta.failure_reasons.retain(|r| {
        !r.starts_with("p99 latency regressed by ")
            && !r.ends_with("HTTP route(s) regressed in status, errors, or latency")
    });
    profile.delta.summary = profile.delta.summary.replace(
        "Verdict `blocked_regression`:",
        &format!("Verdict `{new_verdict}`:"),
    );
    if !profile.delta.summary.contains("host noise floor") {
        profile.delta.summary.push_str(&format!(
            " Raw p99 shift fell within paired A-B-B-A host noise floor (p={:.4}).",
            stats.mann_whitney_p_value
        ));
    }
}

/// Enriches `profile.delta.failure_reasons` and `profile.delta.summary` with detailed
/// provenance for any failed AI-written tests (why AI wrote the test, what it measured,
/// exit code, timing, and failure output excerpt) as well as failed workspace tests.
pub fn enrich_profile_failure_reasons(profile: &mut FeatureComparisonProfile) {
    let Some(discovery) = profile.discovery.as_ref() else {
        return;
    };

    let mut ai_reasons: Vec<String> = Vec::new();
    let mut covered_names: std::collections::HashSet<String> = std::collections::HashSet::new();

    for target in &discovery.measured_test_targets {
        if target.passed {
            continue;
        }
        covered_names.insert(target.name.clone());
        let is_ai = target.origin == "agent_generated";
        let prefix = if is_ai { "AI test" } else { "Test" };
        let exit_str = target
            .exit_code
            .map(|c| format!("exit {c}"))
            .unwrap_or_else(|| {
                if target.timed_out {
                    "timed out".to_string()
                } else {
                    "failed".to_string()
                }
            });
        let timing_str = match (target.baseline_duration_ms, target.candidate_duration_ms) {
            (Some(b), Some(c)) => format!("{b}ms -> {c}ms"),
            (None, Some(c)) => format!("{c}ms"),
            _ => "n/a".to_string(),
        };

        let mut parts = vec![format!(
            "{prefix} `{}` failed ({exit_str}, {timing_str})",
            target.name
        )];
        if let Some(why) = target
            .rationale
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(format!("Why: {why}"));
        }
        if let Some(measures) = target
            .measures
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(format!("Measured: {measures}"));
        }
        if let Some(err) = target
            .failure_output
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let non_empty: Vec<&str> = err
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect();
            let chosen = non_empty
                .iter()
                .rev()
                .find(|l| {
                    l.contains("AssertionError")
                        || l.contains("Error:")
                        || l.contains("Exception")
                        || l.contains("panicked at")
                        || l.contains("FAILED")
                        || l.contains("FAIL:")
                })
                .copied()
                .or_else(|| {
                    if non_empty
                        .first()
                        .is_some_and(|l| l.starts_with("Traceback (most recent call last)"))
                    {
                        non_empty.last().copied()
                    } else {
                        non_empty.first().copied()
                    }
                })
                .unwrap_or(err);
            let clipped = if chosen.chars().count() > 180 {
                let prefix: String = chosen.chars().take(180).collect();
                format!("{prefix}…")
            } else {
                chosen.to_string()
            };
            parts.push(format!("Output: {clipped}"));
        }
        ai_reasons.push(parts.join(" | "));
    }

    if !ai_reasons.is_empty() {
        // Replace generic `Check \`<name>\` failed` entries with the richer per-test explanation.
        profile.delta.failure_reasons.retain(|r| {
            !covered_names
                .iter()
                .any(|name| r.starts_with(&format!("Check `{name}` failed")))
        });
        let mut combined = ai_reasons;
        combined.append(&mut profile.delta.failure_reasons);
        profile.delta.failure_reasons = combined;

        profile.delta.verdict = "blocked_regression".to_string();
        if let Some(first) = profile.delta.failure_reasons.first() {
            profile.delta.summary = format!("{} Failed: {first}", profile.delta.summary);
        }
    }
}

/// Renders a clean, structured Markdown PR report for a [`FeatureComparisonProfile`],
/// including why a PR failed and every AI-written test (why it was written, what it measured,
/// and failure details).
pub fn render_feature_profile_markdown(profile: &FeatureComparisonProfile) -> String {
    let mut out = String::new();
    let verdict_label = match profile.delta.verdict.as_str() {
        "ship_ready" => "PASSED",
        "blocked_regression" => "FAILED",
        _ => "NEEDS REVIEW",
    };
    out.push_str(&format!(
        "## Forgeway Report — **{}** (`{}`)\n\n",
        verdict_label, profile.feature_name
    ));
    out.push_str(&format!(
        "**Refs:** `{}` -> `{}` | **p99:** {:.1}ms ({:+.1}%) | **Memory:** {:.1}MB ({:+.1}MB)\n\n",
        profile.baseline_ref,
        profile.candidate_ref,
        profile.candidate_workload.p99_ms,
        profile.delta.p99_delta_pct,
        profile.candidate_workload.peak_rss_mb,
        profile.delta.peak_rss_delta_mb
    ));

    if !profile.delta.failure_reasons.is_empty() {
        out.push_str("### Why This PR Failed\n");
        for reason in &profile.delta.failure_reasons {
            out.push_str(&format!("- {reason}\n"));
        }
        out.push('\n');
    }

    if let Some(discovery) = &profile.discovery {
        let ai_tests: Vec<_> = discovery
            .measured_test_targets
            .iter()
            .filter(|t| t.origin == "agent_generated")
            .collect();
        if !ai_tests.is_empty() {
            out.push_str("### AI-Written Tests\n\n");
            if !discovery.agent.rationale.trim().is_empty() {
                out.push_str(&format!("{}\n\n", discovery.agent.rationale.trim()));
            }
            out.push_str("| Test | Status | Why Written | What It Measured | Timing |\n");
            out.push_str("| :--- | :---: | :--- | :--- | ---: |\n");
            for t in ai_tests {
                let status = if t.passed { "PASS" } else { "FAIL" };
                let why = t
                    .rationale
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("—");
                let measures = t
                    .measures
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("—");
                let timing = match (t.baseline_duration_ms, t.candidate_duration_ms) {
                    (Some(b), Some(c)) => format!("{b}ms -> {c}ms"),
                    (None, Some(c)) => format!("{c}ms"),
                    _ => "—".to_string(),
                };
                out.push_str(&format!(
                    "| `{}` (`{}`) | `{}` | {} | {} | {} |\n",
                    t.name,
                    t.source_file,
                    status,
                    why.replace('|', "\\|"),
                    measures.replace('|', "\\|"),
                    timing
                ));
            }
            out.push('\n');
        }
    }

    if let Some(g) = &profile.genai {
        out.push_str("### AI\n\n");
        out.push_str("| Metric | Base | Change | Delta |\n");
        out.push_str("| :--- | ---: | ---: | ---: |\n");
        out.push_str(&format!(
            "| Cost/req | ${:.4} | ${:.4} | {:+.1}% |\n",
            g.base.cost_per_req_usd, g.candidate.cost_per_req_usd, g.cost_delta_pct
        ));
        out.push_str(&format!(
            "| Tokens/req | {:.0} | {:.0} | {:+.1}% |\n",
            g.base.tokens_per_req, g.candidate.tokens_per_req, g.tokens_delta_pct
        ));
        out.push_str(&format!(
            "| LLM p95 | {:.1}ms | {:.1}ms | {:+.1}ms |\n",
            g.base.llm_p95_ms, g.candidate.llm_p95_ms, g.llm_p95_delta_ms
        ));
        if g.base.handoffs > 0 || g.candidate.handoffs > 0 {
            out.push_str(&format!(
                "| Handoff p95 | {:.1}ms | {:.1}ms | {:+.1}ms |\n",
                g.base.handoff_p95_ms, g.candidate.handoff_p95_ms, g.handoff_p95_delta_ms
            ));
            out.push_str(&format!(
                "| Handoff OK | {:.1}% | {:.1}% | {:+.1}pp |\n",
                g.base.handoff_success_rate * 100.0,
                g.candidate.handoff_success_rate * 100.0,
                g.handoff_success_delta * 100.0
            ));
        }
        if g.base.guardrail_violations > 0 || g.candidate.guardrail_violations > 0 {
            out.push_str(&format!(
                "| Guardrails | {:.1}% | {:.1}% | {:+.1}pp |\n",
                g.base.guardrail_rate * 100.0,
                g.candidate.guardrail_rate * 100.0,
                g.guardrail_rate_delta * 100.0
            ));
        }
        for (name, cand_val) in &g.candidate.eval_scores {
            let base_str = g
                .base
                .eval_scores
                .get(name)
                .map(|v| format!("{:.2}", v))
                .unwrap_or_else(|| "—".to_string());
            let delta_str = g
                .eval_deltas
                .get(name)
                .map(|d| format!("{:+.2}", d))
                .unwrap_or_else(|| "—".to_string());
            out.push_str(&format!(
                "| `{name}` | {base_str} | {:.2} | {delta_str} |\n",
                cand_val
            ));
        }
        out.push('\n');
    }

    if let Some(stats) = &profile.statistical_comparison {
        out.push_str("### Statistical Speed Confidence\n\n");
        out.push_str(&format!("- {}\n\n", stats.summary));
    }

    if profile.db_post_state_diff.is_some()
        || profile.invariants.is_some()
        || profile.property_exploration.is_some()
        || profile.race_proof.is_some()
        || profile.browser_boundary_probe.is_some()
        || profile.diff_mutations.is_some()
        || !profile.prover_attestations.is_empty()
    {
        out.push_str("### Mathematical & Data Verification\n\n");
        if let Some(db) = &profile.db_post_state_diff {
            let badge = if db.passed { "PASS" } else { "FAIL" };
            out.push_str(&format!(
                "- **Database State (`{badge}`):** {}\n",
                db.summary
            ));
        }
        if let Some(inv) = &profile.invariants {
            let badge = if inv.passed { "PASS" } else { "FAIL" };
            out.push_str(&format!(
                "- **Data Invariants (`{badge}`):** {}/{} passed ({} vacuous)\n",
                inv.passed_rules, inv.total_rules, inv.vacuous_rules
            ));
        }
        if let Some(prop) = &profile.property_exploration {
            let badge = if prop.passed { "PASS" } else { "FAIL" };
            out.push_str(&format!(
                "- **Stateful Property Exploration (`{badge}`):** {}\n",
                prop.summary
            ));
        }
        if let Some(race) = &profile.race_proof {
            let badge = if race.passed { "PASS" } else { "FAIL" };
            out.push_str(&format!(
                "- **Concurrency & Isolation Proof (`{badge}`):** {}\n",
                race.summary
            ));
        }
        if let Some(bf) = &profile.browser_boundary_probe {
            let badge = if bf.passed { "PASS" } else { "FAIL" };
            out.push_str(&format!(
                "- **Frontend Boundary Probe (`{badge}`):** {}\n",
                bf.summary
            ));
        }
        if let Some(muts) = &profile.diff_mutations {
            let badge = if muts.passed { "PASS" } else { "FAIL" };
            out.push_str(&format!(
                "- **Diff Mutation Coverage (`{badge}`):** {}\n",
                muts.summary
            ));
        }
        for att in &profile.prover_attestations {
            let badge = if att.passed { "PASS" } else { "FAIL" };
            out.push_str(&format!(
                "- **Suite `{}` (`{badge}`, `{}`):** {}\n",
                att.name, att.kind, att.summary
            ));
        }
        out.push('\n');
    }

    out
}

/// Convenience builder assembling a full [`FeatureComparisonProfile`] with deterministic ID
/// and UTC timestamp.
#[allow(clippy::too_many_arguments)]
pub fn build_feature_comparison_profile(
    app_name: impl Into<String>,
    feature_name: impl Into<String>,
    baseline_ref: impl Into<String>,
    candidate_ref: impl Into<String>,
    fork_latency_ms: Option<u64>,
    hardware: HostHardwareProfile,
    baseline_build: Option<BuildTimingReport>,
    candidate_build: Option<BuildTimingReport>,
    baseline_workload: WorkloadProfile,
    candidate_workload: WorkloadProfile,
    ci_steps: Vec<CiStepReport>,
    receipt_id: Option<String>,
    receipt_verified: bool,
) -> FeatureComparisonProfile {
    let app_name = app_name.into();
    let feature_name = feature_name.into();
    let baseline_ref = baseline_ref.into();
    let candidate_ref = candidate_ref.into();
    let created_at_utc = now_utc_rfc3339();

    let (delta, recommendations) = compute_feature_comparison_and_recommendations(
        &hardware,
        baseline_build.as_ref(),
        candidate_build.as_ref(),
        &baseline_workload,
        &candidate_workload,
        &ci_steps,
        fork_latency_ms,
    );

    let id_seed = format!(
        "{app_name}:{feature_name}:{baseline_ref}:{candidate_ref}:{created_at_utc}:{}",
        candidate_workload.total_requests
    );
    let profile_id = format!("prof-{}", &sha256_hex(id_seed.as_bytes())[..14]);

    let cpu_profile_delta = match (
        baseline_workload.cpu_profile.as_ref(),
        candidate_workload.cpu_profile.as_ref(),
    ) {
        (Some(base_cpu), Some(cand_cpu)) => Some(crate::diff_cpu_profiles(base_cpu, cand_cpu)),
        _ => None,
    };

    FeatureComparisonProfile {
        profile_id,
        created_at_utc,
        app_name,
        feature_name,
        baseline_ref,
        candidate_ref,
        fork_latency_ms,
        hardware,
        baseline_build,
        candidate_build,
        baseline_workload,
        candidate_workload,
        delta,
        recommendations,
        ci_steps,
        receipt_id,
        receipt_verified,
        emulated_target: None,
        discovery: None,
        cpu_profile_delta,
        genai: None,
        statistical_comparison: None,
        db_post_state_diff: None,
        invariants: None,
        property_exploration: None,
        race_proof: None,
        browser_boundary_probe: None,
        diff_mutations: None,
        prover_attestations: Vec::new(),
    }
}

/// Writes real OTLP [`SpanRecord`]s and [`MetricPoint`]s (`http_requests_total`,
/// `http_request_duration_ms`, `http_request_errors_total`, `aws_cloudfront_cache_hit_ratio`,
/// `aws_lambda_memory_rss_mb`) derived from a measured [`WorkloadProfile`] into `store`,
/// returning the total number of spans + metric points ingested.
pub fn ingest_workload_telemetry(
    store: &TelemetryStore,
    service: &str,
    workload: &WorkloadProfile,
) -> Result<usize, TelemetryError> {
    let service_name = {
        let trimmed = service.trim();
        if !trimmed.is_empty() {
            trimmed.to_string()
        } else if !workload.label.trim().is_empty() {
            workload.label.trim().to_string()
        } else {
            "service".to_string()
        }
    };

    let now_ms = Utc::now().timestamp_millis();
    let window_ms = 10_000i64;
    let start_ms = now_ms - window_ms;
    let start_ts = format_epoch_ms_rfc3339(start_ms);
    let end_ts = format_epoch_ms_rfc3339(now_ms);
    let trace_seed = sha256_hex(
        format!(
            "{service_name}:{}:{}:{now_ms}",
            workload.label, workload.origin
        )
        .as_bytes(),
    );
    let trace_id = trace_seed[..32].to_string();

    let mut spans = Vec::new();
    let mut metrics = Vec::new();
    let mut span_seq = 0u64;

    let mut base_labels = BTreeMap::new();
    base_labels.insert("service".to_string(), service_name.clone());
    if !workload.label.trim().is_empty() {
        base_labels.insert("workload".to_string(), workload.label.trim().to_string());
    }
    if !workload.origin.trim().is_empty() {
        base_labels.insert("origin".to_string(), workload.origin.trim().to_string());
    }

    if !workload.endpoints.is_empty() {
        for ep in &workload.endpoints {
            let emitted_count = (ep.requests as usize).clamp(1, 100);
            let error_slots = if ep.requests == 0 {
                0usize
            } else {
                (((ep.errors as f64) / (ep.requests as f64)) * (emitted_count as f64)).round()
                    as usize
            }
            .min(emitted_count);
            let ok_status = ep
                .status_codes
                .keys()
                .copied()
                .find(|&c| c < 500)
                .or(ep.candidate_status.filter(|&c| c < 500))
                .or(ep.baseline_status.filter(|&c| c < 500))
                .unwrap_or(200);
            let err_status = ep
                .status_codes
                .keys()
                .copied()
                .find(|&c| c >= 500)
                .unwrap_or(500);

            for idx in 0..emitted_count {
                span_seq += 1;
                let frac = if emitted_count <= 1 {
                    1.0
                } else {
                    (idx as f64) / ((emitted_count - 1) as f64)
                };
                let duration_ms = if frac >= 0.99 {
                    sanitize_nonneg(ep.p99_ms.max(ep.max_ms))
                } else if frac >= 0.95 {
                    sanitize_nonneg(ep.p95_ms)
                } else if frac >= 0.90 {
                    sanitize_nonneg(ep.p90_ms)
                } else if frac >= 0.50 {
                    sanitize_nonneg(ep.p50_ms)
                } else {
                    sanitize_nonneg(ep.min_ms.max(ep.p50_ms * 0.5))
                };
                let is_err = idx >= emitted_count.saturating_sub(error_slots);
                let ts_ms = start_ms + ((window_ms as f64) * frac).round() as i64;
                let mut attrs = BTreeMap::new();
                attrs.insert("http.method".to_string(), ep.method.clone());
                attrs.insert("http.route".to_string(), ep.path.clone());
                attrs.insert("workload.label".to_string(), workload.label.clone());
                if !workload.origin.is_empty() {
                    attrs.insert("http.origin".to_string(), workload.origin.clone());
                }
                let span_id = format!("{:016x}", span_seq ^ (now_ms as u64 & 0xffff_0000));
                spans.push(SpanRecord {
                    trace_id: trace_id.clone(),
                    span_id,
                    service_name: service_name.clone(),
                    operation_name: format!("{} {}", ep.method, ep.path),
                    http_route: Some(ep.path.clone()),
                    status_code: if is_err { err_status } else { ok_status },
                    duration_ms,
                    is_error: is_err,
                    attributes: attrs,
                    recorded_at_utc: format_epoch_ms_rfc3339(ts_ms),
                });
            }

            let mut ep_labels = base_labels.clone();
            ep_labels.insert("method".to_string(), ep.method.clone());
            ep_labels.insert("route".to_string(), ep.path.clone());

            // Emit start + end counter samples so both instant queries and `rate(...[5m])`
            // produce live non-empty series immediately.
            metrics.push(MetricPoint {
                service_name: service_name.clone(),
                metric_name: "http_requests_total".to_string(),
                labels: ep_labels.clone(),
                value: 0.0,
                recorded_at_utc: start_ts.clone(),
            });
            metrics.push(MetricPoint {
                service_name: service_name.clone(),
                metric_name: "http_requests_total".to_string(),
                labels: ep_labels.clone(),
                value: ep.requests as f64,
                recorded_at_utc: end_ts.clone(),
            });

            metrics.push(MetricPoint {
                service_name: service_name.clone(),
                metric_name: "http_request_errors_total".to_string(),
                labels: ep_labels.clone(),
                value: 0.0,
                recorded_at_utc: start_ts.clone(),
            });
            metrics.push(MetricPoint {
                service_name: service_name.clone(),
                metric_name: "http_request_errors_total".to_string(),
                labels: ep_labels.clone(),
                value: ep.errors as f64,
                recorded_at_utc: end_ts.clone(),
            });

            for (quantile, val) in [
                ("0.50", ep.p50_ms),
                ("0.95", ep.p95_ms),
                ("0.99", ep.p99_ms),
            ] {
                let mut q_labels = ep_labels.clone();
                q_labels.insert("quantile".to_string(), quantile.to_string());
                metrics.push(MetricPoint {
                    service_name: service_name.clone(),
                    metric_name: "http_request_duration_ms".to_string(),
                    labels: q_labels,
                    value: sanitize_nonneg(val),
                    recorded_at_utc: end_ts.clone(),
                });
            }
        }
    } else if workload.total_requests > 0 {
        metrics.push(MetricPoint {
            service_name: service_name.clone(),
            metric_name: "http_requests_total".to_string(),
            labels: base_labels.clone(),
            value: 0.0,
            recorded_at_utc: start_ts.clone(),
        });
        metrics.push(MetricPoint {
            service_name: service_name.clone(),
            metric_name: "http_requests_total".to_string(),
            labels: base_labels.clone(),
            value: workload.total_requests as f64,
            recorded_at_utc: end_ts.clone(),
        });
        metrics.push(MetricPoint {
            service_name: service_name.clone(),
            metric_name: "http_request_errors_total".to_string(),
            labels: base_labels.clone(),
            value: 0.0,
            recorded_at_utc: start_ts.clone(),
        });
        metrics.push(MetricPoint {
            service_name: service_name.clone(),
            metric_name: "http_request_errors_total".to_string(),
            labels: base_labels.clone(),
            value: workload.total_errors as f64,
            recorded_at_utc: end_ts.clone(),
        });
        for (quantile, val) in [
            ("0.50", workload.p50_ms),
            ("0.95", workload.p95_ms),
            ("0.99", workload.p99_ms),
        ] {
            let mut q_labels = base_labels.clone();
            q_labels.insert("quantile".to_string(), quantile.to_string());
            metrics.push(MetricPoint {
                service_name: service_name.clone(),
                metric_name: "http_request_duration_ms".to_string(),
                labels: q_labels,
                value: sanitize_nonneg(val),
                recorded_at_utc: end_ts.clone(),
            });
        }
    }

    if let Some(ref edge) = workload.aws_edge_metrics {
        metrics.push(MetricPoint {
            service_name: service_name.clone(),
            metric_name: "aws_cloudfront_cache_hit_ratio".to_string(),
            labels: base_labels.clone(),
            value: (sanitize_nonneg(edge.cache_hit_rate_pct) / 100.0).clamp(0.0, 1.0),
            recorded_at_utc: end_ts.clone(),
        });
    }

    if workload.peak_rss_mb.is_finite() && workload.peak_rss_mb > 0.0 {
        metrics.push(MetricPoint {
            service_name: service_name.clone(),
            metric_name: "aws_lambda_memory_rss_mb".to_string(),
            labels: base_labels,
            value: round2(workload.peak_rss_mb),
            recorded_at_utc: end_ts,
        });
    }

    let spans_written = store.insert_spans(&spans)?;
    let metrics_written = store.insert_metrics(&metrics)?;
    Ok(spans_written + metrics_written)
}

fn format_epoch_ms_rfc3339(epoch_ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(epoch_ms)
        .unwrap_or_else(Utc::now)
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Returns `true` when [`AwsEdgeTelemetry`] reflects real AWS / CloudFront edge
/// observations rather than a purely local `/api/health` probe.
fn is_aws_cloud_edge(edge: &AwsEdgeTelemetry) -> bool {
    edge.cloudfront_detected
        || edge.http3_advertised
        || !edge.edge_pops.is_empty()
        || edge.runtime_region.is_some()
        || edge
            .runtime_platform
            .as_deref()
            .map(|p| {
                let lower = p.to_ascii_lowercase();
                lower.contains("aws") || lower.contains("lambda") || lower.contains("cloudfront")
            })
            .unwrap_or(false)
}

/// Builds an [`AwsLiveDeploymentOverview`] from `config.aws` and the newest observed
/// [`AwsEdgeTelemetry`] across `feature_profiles`, preferring real AWS/CloudFront edge
/// telemetry over local-only probes and returning `None` when neither `[aws]` config
/// metadata nor edge telemetry is present.
pub fn build_aws_live_overview(
    config: &ForgewayConfig,
    feature_profiles: &[FeatureComparisonProfile],
) -> Option<AwsLiveDeploymentOverview> {
    build_aws_live_overview_with_cached_edge(config, feature_profiles, None)
}

/// Loads persisted live AWS edge telemetry from `<root>/.forgeway/aws-edge-live.json` if present.
pub fn load_live_aws_edge_file(path: &Path) -> Option<AwsEdgeTelemetry> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<AwsEdgeTelemetry>(&raw).ok()
}

/// Persists live AWS edge telemetry atomically to `<root>/.forgeway/aws-edge-live.json`.
pub fn save_live_aws_edge_file(path: &Path, edge: &AwsEdgeTelemetry) -> Result<(), TelemetryError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_string_pretty(edge)?;
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Same as [`build_aws_live_overview`], also accepting an optional cached live AWS edge probe
/// (`.forgeway/aws-edge-live.json`) so apples-to-apples local sandbox portfolios still surface
/// live production CloudFront/Lambda edge metrics on the AWS Cloud & Edge tab.
pub fn build_aws_live_overview_with_cached_edge(
    config: &ForgewayConfig,
    feature_profiles: &[FeatureComparisonProfile],
    cached_edge: Option<AwsEdgeTelemetry>,
) -> Option<AwsLiveDeploymentOverview> {
    let latest_edge = feature_profiles
        .iter()
        .find_map(|p| {
            let cand = p.candidate_workload.aws_edge_metrics.as_ref();
            let base = p.baseline_workload.aws_edge_metrics.as_ref();
            if let Some(edge) = cand.filter(|e| is_aws_cloud_edge(e)) {
                return Some(edge.clone());
            }
            if let Some(edge) = base.filter(|e| is_aws_cloud_edge(e)) {
                return Some(edge.clone());
            }
            None
        })
        .or_else(|| cached_edge.filter(is_aws_cloud_edge))
        .or_else(|| {
            feature_profiles.iter().find_map(|p| {
                p.candidate_workload
                    .aws_edge_metrics
                    .clone()
                    .or_else(|| p.baseline_workload.aws_edge_metrics.clone())
            })
        });

    if config.aws.is_empty() && latest_edge.is_none() {
        return None;
    }

    let region = config
        .aws
        .region
        .clone()
        .or_else(|| latest_edge.as_ref().and_then(|e| e.runtime_region.clone()))
        .unwrap_or_else(|| "us-east-1".to_string());
    let architecture = config
        .aws
        .architecture
        .clone()
        .or_else(|| {
            latest_edge
                .as_ref()
                .and_then(|e| e.runtime_platform.clone())
        })
        .unwrap_or_else(|| "aws-serverless".to_string());

    Some(AwsLiveDeploymentOverview {
        account_id: config.aws.account_id.clone(),
        region,
        architecture,
        live_url: config.aws.live_url.clone(),
        cloudfront_distribution_id: config.aws.cloudfront_distribution_id.clone(),
        cloudfront_domain: config.aws.cloudfront_domain.clone(),
        lambda_function_name: config.aws.lambda_function_name.clone(),
        s3_assets_bucket: config.aws.s3_assets_bucket.clone(),
        ecr_repository: config.aws.ecr_repository.clone(),
        cloudformation_stack: config.aws.cloudformation_stack.clone(),
        acm_certificate_arn: config.aws.acm_certificate_arn.clone(),
        edge_telemetry: latest_edge,
    })
}

/// Computes a 100%-precision, invariant-verified [`FeaturePortfolioAggregate`] across a slice
/// of [`FeatureComparisonProfile`] runs. Returns `None` when `profiles` is empty.
///
/// Profiles are ordered chronologically (oldest -> newest) inside `features` so feature
/// sequences `F01..FN` render naturally across graphs and tables.
pub fn compute_feature_portfolio_aggregate(
    profiles: &[FeatureComparisonProfile],
) -> Option<FeaturePortfolioAggregate> {
    if profiles.is_empty() {
        return None;
    }

    // Order chronologically by `created_at_utc`, then `feature_name`, then `profile_id` for
    // deterministic rendering of `F01..F20` portfolios.
    let mut ordered: Vec<&FeatureComparisonProfile> = profiles.iter().collect();
    ordered.sort_by(|a, b| {
        a.created_at_utc
            .cmp(&b.created_at_utc)
            .then_with(|| a.feature_name.cmp(&b.feature_name))
            .then_with(|| a.profile_id.cmp(&b.profile_id))
    });

    let app_name = ordered
        .last()
        .map(|p| p.app_name.clone())
        .unwrap_or_else(|| "app".to_string());
    let total_features = ordered.len();

    let mut verified_receipts_count = 0usize;
    let mut ship_ready_count = 0usize;
    let mut review_perf_count = 0usize;
    let mut blocked_regression_count = 0usize;
    let mut total_requests_measured = 0u64;
    let mut total_errors_observed = 0u64;
    let mut total_endpoints_added = 0u32;
    let mut total_endpoints_changed = 0u32;
    let mut total_endpoints_regressed = 0u32;

    let mut v_p50_delta = Vec::with_capacity(total_features);
    let mut v_p95_delta = Vec::with_capacity(total_features);
    let mut v_p99_delta = Vec::with_capacity(total_features);
    let mut v_p99_delta_pct = Vec::with_capacity(total_features);
    let mut v_rps_delta_pct = Vec::with_capacity(total_features);
    let mut v_cand_p50 = Vec::with_capacity(total_features);
    let mut v_cand_p95 = Vec::with_capacity(total_features);
    let mut v_cand_p99 = Vec::with_capacity(total_features);
    let mut v_cand_rps = Vec::with_capacity(total_features);
    let mut v_cand_rss = Vec::with_capacity(total_features);
    let mut v_rss_delta = Vec::with_capacity(total_features);
    let mut v_build_ms = Vec::with_capacity(total_features);
    let mut v_build_delta_ms = Vec::with_capacity(total_features);
    let mut v_fork_ms = Vec::with_capacity(total_features);

    // Per-tier accumulators keyed by canonical tier order
    struct TierAcc {
        tier_name: String,
        target_rpm: u64,
        total_vcpus: Vec<f64>,
        p99: Vec<f64>,
        headroom: Vec<f64>,
    }
    let mut tier_accs: BTreeMap<usize, TierAcc> = BTreeMap::new();

    // Per-endpoint accumulators keyed by (method, path)
    #[derive(Default)]
    struct EpAcc {
        features_count: usize,
        total_requests: u64,
        total_errors: u64,
        base_p99s: Vec<f64>,
        cand_p99s: Vec<f64>,
        delta_p99s: Vec<f64>,
        times_changed: usize,
        times_regressed: usize,
    }
    let mut ep_accs: BTreeMap<(String, String), EpAcc> = BTreeMap::new();

    let mut features = Vec::with_capacity(total_features);

    for (idx, p) in ordered.iter().enumerate() {
        if p.receipt_verified {
            verified_receipts_count += 1;
        }
        match p.delta.verdict.as_str() {
            "blocked_regression" => blocked_regression_count += 1,
            "review_perf" => review_perf_count += 1,
            _ => ship_ready_count += 1,
        }

        let base_req = p.baseline_workload.total_requests;
        let cand_req = p.candidate_workload.total_requests;
        total_requests_measured = total_requests_measured
            .saturating_add(base_req)
            .saturating_add(cand_req);
        total_errors_observed = total_errors_observed
            .saturating_add(p.baseline_workload.total_errors)
            .saturating_add(p.candidate_workload.total_errors);

        total_endpoints_added = total_endpoints_added.saturating_add(p.delta.endpoints_added);
        total_endpoints_changed = total_endpoints_changed.saturating_add(p.delta.endpoints_changed);
        total_endpoints_regressed =
            total_endpoints_regressed.saturating_add(p.delta.endpoints_regressed);

        let base_p50 = round3(sanitize_nonneg(p.baseline_workload.p50_ms));
        let cand_p50 = round3(sanitize_nonneg(p.candidate_workload.p50_ms));
        let p50_delta = round3(cand_p50 - base_p50);

        let base_p95 = round3(sanitize_nonneg(p.baseline_workload.p95_ms));
        let cand_p95 = round3(sanitize_nonneg(p.candidate_workload.p95_ms));
        let p95_delta = round3(cand_p95 - base_p95);

        let base_p99 = round3(sanitize_nonneg(p.baseline_workload.p99_ms));
        let cand_p99 = round3(sanitize_nonneg(p.candidate_workload.p99_ms));
        let p99_delta = round3(cand_p99 - base_p99);
        let p99_delta_pct = safe_pct_delta(base_p99, cand_p99);

        let base_rps = round2(sanitize_nonneg(p.baseline_workload.throughput_rps));
        let cand_rps = round2(sanitize_nonneg(p.candidate_workload.throughput_rps));
        let rps_delta_pct = safe_pct_delta(base_rps, cand_rps);

        let base_rss = round2(if sanitize_nonneg(p.baseline_workload.peak_rss_mb) > 0.0 {
            sanitize_nonneg(p.baseline_workload.peak_rss_mb)
        } else {
            p.baseline_build
                .as_ref()
                .map(|b| sanitize_nonneg(b.peak_rss_mb))
                .unwrap_or(0.0)
        });
        let cand_rss = round2(if sanitize_nonneg(p.candidate_workload.peak_rss_mb) > 0.0 {
            sanitize_nonneg(p.candidate_workload.peak_rss_mb)
        } else {
            p.candidate_build
                .as_ref()
                .map(|b| sanitize_nonneg(b.peak_rss_mb))
                .unwrap_or(0.0)
        });
        let rss_delta = round2(cand_rss - base_rss);

        let build_ms = p
            .candidate_build
            .as_ref()
            .map(|b| b.duration_ms)
            .unwrap_or(0);
        let build_delta_ms = p.delta.build_duration_delta_ms;
        let cand_err_pct =
            round2(sanitize_nonneg(p.candidate_workload.error_rate).clamp(0.0, 1.0) * 100.0);

        v_p50_delta.push(p50_delta);
        v_p95_delta.push(p95_delta);
        v_p99_delta.push(p99_delta);
        v_p99_delta_pct.push(p99_delta_pct);
        v_rps_delta_pct.push(rps_delta_pct);
        v_cand_p50.push(cand_p50);
        v_cand_p95.push(cand_p95);
        v_cand_p99.push(cand_p99);
        v_cand_rps.push(cand_rps);
        v_cand_rss.push(cand_rss);
        v_rss_delta.push(rss_delta);
        if build_ms > 0 {
            v_build_ms.push(build_ms as f64);
        }
        v_build_delta_ms.push(build_delta_ms as f64);
        if let Some(fms) = p.fork_latency_ms {
            v_fork_ms.push(fms as f64);
        }

        for (t_idx, rec) in p.recommendations.iter().enumerate() {
            let order_key = TRAFFIC_TIERS
                .iter()
                .position(|spec| spec.name == rec.tier_name)
                .unwrap_or(100 + t_idx);
            let acc = tier_accs.entry(order_key).or_insert_with(|| TierAcc {
                tier_name: rec.tier_name.clone(),
                target_rpm: rec.target_rpm,
                total_vcpus: Vec::new(),
                p99: Vec::new(),
                headroom: Vec::new(),
            });
            let total_vcpus = (rec.compute_vcpus.saturating_mul(rec.replicas)) as f64;
            acc.total_vcpus.push(total_vcpus);
            acc.p99.push(sanitize_nonneg(rec.projected_p99_ms));
            acc.headroom.push(sanitize_nonneg(rec.headroom_pct));
        }

        // Cross-feature endpoint impact matrix
        let base_ep_map: BTreeMap<(&str, &str), &EndpointLatencyStats> = p
            .baseline_workload
            .endpoints
            .iter()
            .map(|e| ((e.method.as_str(), e.path.as_str()), e))
            .collect();
        for cand_ep in &p.candidate_workload.endpoints {
            let key = (cand_ep.method.clone(), cand_ep.path.clone());
            let acc = ep_accs.entry(key).or_default();
            acc.features_count += 1;
            acc.total_requests = acc.total_requests.saturating_add(cand_ep.requests);
            acc.total_errors = acc.total_errors.saturating_add(cand_ep.errors);
            let c_p99 = round3(sanitize_nonneg(cand_ep.p99_ms));
            acc.cand_p99s.push(c_p99);
            if let Some(base_ep) =
                base_ep_map.get(&(cand_ep.method.as_str(), cand_ep.path.as_str()))
            {
                let b_p99 = round3(sanitize_nonneg(base_ep.p99_ms));
                acc.base_p99s.push(b_p99);
                acc.delta_p99s.push(round3(c_p99 - b_p99));
                if cand_ep.body_changed || cand_ep.baseline_status != cand_ep.candidate_status {
                    acc.times_changed += 1;
                }
                let status_reg = matches!(
                    (cand_ep.baseline_status, cand_ep.candidate_status),
                    (Some(b), Some(c)) if b < 500 && c >= 500
                );
                let err_reg = cand_ep.errors > base_ep.errors
                    && cand_ep.requests > 0
                    && ((cand_ep.errors as f64) / (cand_ep.requests as f64)) > 0.02;
                let lat_reg = c_p99 > b_p99 * 1.50 && (c_p99 - b_p99) > 25.0;
                if status_reg || err_reg || lat_reg {
                    acc.times_regressed += 1;
                }
            } else {
                acc.times_changed += 1;
                if cand_ep.errors > 0 {
                    acc.times_regressed += 1;
                }
            }
        }

        features.push(FeatureAggregateRow {
            index: idx + 1,
            profile_id: p.profile_id.clone(),
            feature_name: p.feature_name.clone(),
            baseline_ref: p.baseline_ref.clone(),
            candidate_ref: p.candidate_ref.clone(),
            verdict: p.delta.verdict.clone(),
            receipt_verified: p.receipt_verified,
            baseline_requests: base_req,
            candidate_requests: cand_req,
            baseline_p50_ms: base_p50,
            candidate_p50_ms: cand_p50,
            p50_delta_ms: p50_delta,
            baseline_p95_ms: base_p95,
            candidate_p95_ms: cand_p95,
            p95_delta_ms: p95_delta,
            baseline_p99_ms: base_p99,
            candidate_p99_ms: cand_p99,
            p99_delta_ms: p99_delta,
            p99_delta_pct,
            baseline_rps: base_rps,
            candidate_rps: cand_rps,
            rps_delta_pct,
            baseline_rss_mb: base_rss,
            candidate_rss_mb: cand_rss,
            peak_rss_delta_mb: rss_delta,
            build_duration_ms: build_ms,
            build_duration_delta_ms: build_delta_ms,
            fork_latency_ms: p.fork_latency_ms,
            candidate_error_rate_pct: cand_err_pct,
            endpoints_added: p.delta.endpoints_added,
            endpoints_changed: p.delta.endpoints_changed,
            endpoints_regressed: p.delta.endpoints_regressed,
        });
    }

    let tf_f = total_features as f64;
    let ship_ready_pct = round2((ship_ready_count as f64 / tf_f) * 100.0);
    let review_perf_pct = round2((review_perf_count as f64 / tf_f) * 100.0);
    let blocked_regression_pct = round2((blocked_regression_count as f64 / tf_f) * 100.0);

    let aggregate_error_rate_pct = if total_requests_measured > 0 {
        round2(((total_errors_observed as f64) / (total_requests_measured as f64)) * 100.0)
    } else {
        0.0
    };

    let tiers: Vec<TierAggregateSummary> = tier_accs
        .into_values()
        .map(|acc| {
            let mean_total_vcpus = if acc.total_vcpus.is_empty() {
                0.0
            } else {
                round2(
                    acc.total_vcpus.iter().copied().sum::<f64>() / (acc.total_vcpus.len() as f64),
                )
            };
            let p99_stats = compute_distribution_stats(&acc.p99, 2);
            let headroom_stats = compute_distribution_stats(&acc.headroom, 2);
            TierAggregateSummary {
                tier_name: acc.tier_name,
                target_rpm: acc.target_rpm,
                feature_count: acc.total_vcpus.len(),
                mean_total_vcpus,
                mean_projected_p99_ms: p99_stats.mean,
                mean_headroom_pct: headroom_stats.mean,
            }
        })
        .collect();

    let mut endpoints: Vec<EndpointAggregateImpact> = ep_accs
        .into_iter()
        .map(|((method, path), acc)| {
            let base_stats = compute_distribution_stats(&acc.base_p99s, 3);
            let cand_stats = compute_distribution_stats(&acc.cand_p99s, 3);
            let delta_stats = compute_distribution_stats(&acc.delta_p99s, 3);
            let mean_delta = if !acc.delta_p99s.is_empty() {
                delta_stats.mean
            } else {
                0.0
            };
            let max_delta = if !acc.delta_p99s.is_empty() {
                delta_stats.max
            } else {
                0.0
            };
            let mean_delta_pct = if base_stats.mean > 1e-9 && !acc.base_p99s.is_empty() {
                round2((mean_delta / base_stats.mean) * 100.0)
            } else {
                0.0
            };
            let error_rate_pct = if acc.total_requests > 0 {
                round2(((acc.total_errors as f64) / (acc.total_requests as f64)) * 100.0)
            } else {
                0.0
            };
            EndpointAggregateImpact {
                method,
                path,
                features_count: acc.features_count,
                total_requests: acc.total_requests,
                total_errors: acc.total_errors,
                error_rate_pct,
                mean_baseline_p99_ms: base_stats.mean,
                mean_candidate_p99_ms: cand_stats.mean,
                mean_delta_p99_ms: mean_delta,
                max_delta_p99_ms: max_delta,
                mean_delta_pct,
                times_changed: acc.times_changed,
                times_regressed: acc.times_regressed,
            }
        })
        .collect();
    endpoints.sort_by(|a, b| {
        b.features_count
            .cmp(&a.features_count)
            .then_with(|| b.mean_delta_p99_ms.total_cmp(&a.mean_delta_p99_ms))
            .then_with(|| a.path.cmp(&b.path))
    });

    let fastest_feature_id = features
        .iter()
        .min_by(|a, b| a.p99_delta_ms.total_cmp(&b.p99_delta_ms))
        .map(|r| r.profile_id.clone());
    let heaviest_regression_id = features
        .iter()
        .max_by(|a, b| a.p99_delta_ms.total_cmp(&b.p99_delta_ms))
        .map(|r| r.profile_id.clone());

    let mut aggregate = FeaturePortfolioAggregate {
        app_name,
        total_features,
        verified_receipts_count,
        ship_ready_count,
        review_perf_count,
        blocked_regression_count,
        ship_ready_pct,
        review_perf_pct,
        blocked_regression_pct,
        total_requests_measured,
        total_errors_observed,
        aggregate_error_rate_pct,
        total_endpoints_added,
        total_endpoints_changed,
        total_endpoints_regressed,
        p50_delta_ms: compute_distribution_stats(&v_p50_delta, 3),
        p95_delta_ms: compute_distribution_stats(&v_p95_delta, 3),
        p99_delta_ms: compute_distribution_stats(&v_p99_delta, 3),
        p99_delta_pct: compute_distribution_stats(&v_p99_delta_pct, 2),
        rps_delta_pct: compute_distribution_stats(&v_rps_delta_pct, 2),
        candidate_p50_ms: compute_distribution_stats(&v_cand_p50, 3),
        candidate_p95_ms: compute_distribution_stats(&v_cand_p95, 3),
        candidate_p99_ms: compute_distribution_stats(&v_cand_p99, 3),
        candidate_rps: compute_distribution_stats(&v_cand_rps, 2),
        candidate_rss_mb: compute_distribution_stats(&v_cand_rss, 2),
        peak_rss_delta_mb: compute_distribution_stats(&v_rss_delta, 2),
        build_duration_ms: compute_distribution_stats(&v_build_ms, 2),
        build_duration_delta_ms: compute_distribution_stats(&v_build_delta_ms, 2),
        fork_latency_ms: compute_distribution_stats(&v_fork_ms, 2),
        tiers,
        endpoints,
        features,
        fastest_feature_id,
        heaviest_regression_id,
        precision_verified: false,
        invariants_checked: 0,
    };

    let (verified, checked) = verify_aggregate_precision(&aggregate);
    aggregate.precision_verified = verified;
    aggregate.invariants_checked = checked;
    Some(aggregate)
}

/// Evaluates 12 mathematical precision invariants over a [`FeaturePortfolioAggregate`],
/// returning `(all_passed, invariants_checked)`.
pub fn verify_aggregate_precision(agg: &FeaturePortfolioAggregate) -> (bool, usize) {
    let mut checked = 0usize;
    let mut ok = true;

    let mut check = |cond: bool| {
        checked += 1;
        if !cond {
            ok = false;
        }
    };

    // 1. Exact feature row count
    check(agg.total_features == agg.features.len() && agg.total_features > 0);
    // 2. Verdict counts partition total_features exactly
    check(
        agg.ship_ready_count + agg.review_perf_count + agg.blocked_regression_count
            == agg.total_features,
    );
    // 3. Verdict percentages sum to 100.0% within 0.02% rounding tolerance
    check(
        ((agg.ship_ready_pct + agg.review_perf_pct + agg.blocked_regression_pct) - 100.0).abs()
            <= 0.02,
    );
    // 4. Verified receipts bound
    check(agg.verified_receipts_count <= agg.total_features);
    // 5. Total measured requests equals exact sum of baseline + candidate requests across rows
    let summed_reqs: u64 = agg
        .features
        .iter()
        .map(|r| r.baseline_requests.saturating_add(r.candidate_requests))
        .sum();
    check(agg.total_requests_measured == summed_reqs);
    // 6. Aggregate error rate matches exact error ratio
    let expected_err_pct = if agg.total_requests_measured > 0 {
        round2(((agg.total_errors_observed as f64) / (agg.total_requests_measured as f64)) * 100.0)
    } else {
        0.0
    };
    check((agg.aggregate_error_rate_pct - expected_err_pct).abs() <= 0.01);
    // 7. Every distribution stat is finite and strictly ordered (min <= p50 <= p95 <= max, std_dev >= 0)
    let all_dists = [
        &agg.p50_delta_ms,
        &agg.p95_delta_ms,
        &agg.p99_delta_ms,
        &agg.p99_delta_pct,
        &agg.rps_delta_pct,
        &agg.candidate_p50_ms,
        &agg.candidate_p95_ms,
        &agg.candidate_p99_ms,
        &agg.candidate_rps,
        &agg.candidate_rss_mb,
        &agg.peak_rss_delta_mb,
        &agg.build_duration_ms,
        &agg.build_duration_delta_ms,
        &agg.fork_latency_ms,
    ];
    let dists_ok = all_dists.iter().all(|d| {
        let vals = [d.min, d.p50, d.mean, d.p95, d.max, d.std_dev, d.sum];
        vals.iter().all(|v| v.is_finite())
            && d.std_dev >= 0.0
            && (d.count == 0 || (d.min <= d.p50 && d.p50 <= d.p95 && d.p95 <= d.max))
    });
    check(dists_ok);
    // 8. Every feature row latency delta equals exact candidate - baseline
    check(agg.features.iter().all(|r| {
        (r.p99_delta_ms - round3(r.candidate_p99_ms - r.baseline_p99_ms)).abs() <= 0.002
            && (r.p50_delta_ms - round3(r.candidate_p50_ms - r.baseline_p50_ms)).abs() <= 0.002
            && (r.p95_delta_ms - round3(r.candidate_p95_ms - r.baseline_p95_ms)).abs() <= 0.002
    }));
    // 9. Endpoint delta counts match exact sum across feature rows
    let sum_added: u32 = agg
        .features
        .iter()
        .fold(0u32, |acc, r| acc.saturating_add(r.endpoints_added));
    let sum_changed: u32 = agg
        .features
        .iter()
        .fold(0u32, |acc, r| acc.saturating_add(r.endpoints_changed));
    let sum_regressed: u32 = agg
        .features
        .iter()
        .fold(0u32, |acc, r| acc.saturating_add(r.endpoints_regressed));
    check(
        agg.total_endpoints_added == sum_added
            && agg.total_endpoints_changed == sum_changed
            && agg.total_endpoints_regressed == sum_regressed,
    );
    // 10. Every tier summary has valid positive capacity, latency, and headroom bounds
    check(agg.tiers.iter().all(|t| {
        t.feature_count <= agg.total_features
            && t.mean_total_vcpus.is_finite()
            && (t.feature_count == 0 || t.mean_total_vcpus >= 1.0)
            && t.mean_projected_p99_ms.is_finite()
            && t.mean_projected_p99_ms >= 0.0
            && t.mean_headroom_pct.is_finite()
            && (0.0..=100.0).contains(&t.mean_headroom_pct)
    }));
    // 11. Tier target RPM is strictly increasing and mean_total_vcpus is monotonically non-decreasing
    check(agg.tiers.windows(2).all(|w| {
        w[0].target_rpm < w[1].target_rpm && w[0].mean_total_vcpus <= w[1].mean_total_vcpus + 0.01
    }));
    // 12. Zero non-finite values across all rows and endpoint rollups
    let all_finite = agg.features.iter().all(|r| {
        [
            r.baseline_p50_ms,
            r.candidate_p50_ms,
            r.p50_delta_ms,
            r.baseline_p95_ms,
            r.candidate_p95_ms,
            r.p95_delta_ms,
            r.baseline_p99_ms,
            r.candidate_p99_ms,
            r.p99_delta_ms,
            r.p99_delta_pct,
            r.baseline_rps,
            r.candidate_rps,
            r.rps_delta_pct,
            r.baseline_rss_mb,
            r.candidate_rss_mb,
            r.peak_rss_delta_mb,
            r.candidate_error_rate_pct,
        ]
        .iter()
        .all(|v| v.is_finite())
    }) && agg.endpoints.iter().all(|e| {
        [
            e.error_rate_pct,
            e.mean_baseline_p99_ms,
            e.mean_candidate_p99_ms,
            e.mean_delta_p99_ms,
            e.max_delta_p99_ms,
            e.mean_delta_pct,
        ]
        .iter()
        .all(|v| v.is_finite())
    });
    check(all_finite);

    (ok, checked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_hardware_detection_returns_real_sane_specs() {
        let hw = detect_host_hardware_profile();
        assert!(!hw.hostname.is_empty());
        assert_eq!(hw.os, std::env::consts::OS);
        assert_eq!(hw.arch, std::env::consts::ARCH);
        assert!(!hw.cpu_model.is_empty());
        assert!(hw.physical_cores >= 1);
        assert!(hw.logical_cores >= hw.physical_cores);
        assert!(hw.total_ram_gib > 0.0 && hw.total_ram_gib.is_finite());
        assert!(hw.available_ram_gib >= 0.0 && hw.available_ram_gib <= hw.total_ram_gib + 0.01);
        assert!(hw.compute_power_index > 0.0 && hw.compute_power_index.is_finite());
        assert!(matches!(
            hw.machine_tier.as_str(),
            "workstation" | "ci-runner" | "cloud-node"
        ));
    }

    #[test]
    fn parses_macos_and_linux_time_outputs() {
        let mac_stderr = "\
        0.42 real         0.18 user         0.05 sys
  134217728  maximum resident set size
";
        let (rss, user, sys) = parse_macos_time_l_stderr(mac_stderr);
        assert!((rss - 128.0).abs() < 0.01);
        assert_eq!(user, 180);
        assert_eq!(sys, 50);

        let linux_stderr = "\
\tUser time (seconds): 1.25
\tSystem time (seconds): 0.30
\tMaximum resident set size (kbytes): 65536
";
        let (rss_l, user_l, sys_l) = parse_linux_time_v_stderr(linux_stderr);
        assert!((rss_l - 64.0).abs() < 0.01);
        assert_eq!(user_l, 1250);
        assert_eq!(sys_l, 300);
    }

    #[test]
    fn parses_linux_cpuinfo_meminfo_and_df_k() {
        let cpuinfo = "\
processor\t: 0
model name\t: AMD EPYC 7R13 Processor
physical id\t: 0
core id\t\t: 0

processor\t: 1
model name\t: AMD EPYC 7R13 Processor
physical id\t: 0
core id\t\t: 0

processor\t: 2
model name\t: AMD EPYC 7R13 Processor
physical id\t: 0
core id\t\t: 1
";
        let (model, phys, logi) = parse_linux_cpuinfo(cpuinfo, 1);
        assert_eq!(model, "AMD EPYC 7R13 Processor");
        assert_eq!(phys, 2);
        assert_eq!(logi, 3);

        let meminfo = "MemTotal:       16777216 kB\nMemFree:         2097152 kB\nMemAvailable:    8388608 kB\n";
        let (tot, avail) = parse_linux_meminfo(meminfo);
        assert!((tot - 16.0).abs() < 0.01);
        assert!((avail - 8.0).abs() < 0.01);

        let df = "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/disk3s1 104857600 52428800 52428800 50% /\n";
        let (dt, dfree) = parse_df_k_output(df);
        assert!((dt - 100.0).abs() < 0.01);
        assert!((dfree - 50.0).abs() < 0.01);
    }

    #[test]
    fn measure_command_profile_runs_real_child_process() {
        let dir = tempfile::tempdir().expect("tempdir");
        let argv = vec!["echo".to_string(), "forgeway-profiler-ok".to_string()];
        let report =
            measure_command_profile("echo-test", &argv, dir.path(), &BTreeMap::new()).unwrap();
        assert!(report.succeeded);
        assert_eq!(report.exit_code, 0);
        assert_eq!(report.label, "echo-test");
        assert!(report.peak_rss_mb.is_finite() && report.peak_rss_mb >= 0.0);
    }

    #[test]
    fn parses_emulated_target_presets_and_custom_specs() {
        assert_eq!(
            parse_emulated_target_preset("serverless-fn-512").unwrap(),
            ("serverless-fn-512".to_string(), 0.5, 512)
        );
        assert_eq!(
            parse_emulated_target_preset("aws-fargate-nano").unwrap(),
            ("aws-fargate-nano".to_string(), 0.5, 512)
        );
        assert_eq!(
            parse_emulated_target_preset("vercel-fn-512").unwrap(),
            ("vercel-fn-512".to_string(), 0.5, 512)
        );
        assert_eq!(
            parse_emulated_target_preset("aws-t4g-nano").unwrap(),
            ("aws-t4g-nano".to_string(), 0.5, 512)
        );
        assert_eq!(
            parse_emulated_target_preset("aws-t4g-micro").unwrap(),
            ("aws-t4g-micro".to_string(), 1.0, 1024)
        );
        assert_eq!(
            parse_emulated_target_preset("aws-t4g-small").unwrap(),
            ("aws-t4g-small".to_string(), 2.0, 2048)
        );
        assert_eq!(
            parse_emulated_target_preset("aws-t4g-medium").unwrap(),
            ("aws-t4g-medium".to_string(), 2.0, 4096)
        );
        let (name, vcpus, ram) = parse_emulated_target_preset("0.5:512").unwrap();
        assert_eq!(name, "custom-0.50vcpu-512mb");
        assert!((vcpus - 0.5).abs() < 1e-6);
        assert_eq!(ram, 512);

        assert!(parse_emulated_target_preset("").is_err());
        assert!(parse_emulated_target_preset("nonexistent-sku").is_err());
        assert!(parse_emulated_target_preset("0:512").is_err());
        assert!(parse_emulated_target_preset("1:16").is_err());
    }

    #[test]
    fn builds_constrained_commands_for_linux_lima_and_macos() {
        let cmd = vec!["node".to_string(), "server.js".to_string()];

        // Linux with systemd-run -> real cgroup v2 CPUQuota + MemoryMax
        let linux_plan =
            build_constrained_command_for_platform("aws-fargate-nano", &cmd, None, "linux", true)
                .unwrap();
        assert_eq!(linux_plan.program, "systemd-run");
        assert_eq!(linux_plan.enforcement_mode, "linux-cgroup-v2");
        assert!(linux_plan.enforced);
        assert!(linux_plan.args.contains(&"CPUQuota=50%".to_string()));
        assert!(linux_plan.args.contains(&"MemoryMax=512M".to_string()));
        assert_eq!(
            linux_plan.args.last().map(String::as_str),
            Some("server.js")
        );

        // Lima VM from macOS -> limactl shell <vm> -- systemd-run ...
        let lima_plan = build_constrained_command_for_platform(
            "aws-t4g-micro",
            &cmd,
            Some("forgeway-vm"),
            "macos",
            false,
        )
        .unwrap();
        assert_eq!(lima_plan.program, "limactl");
        assert_eq!(lima_plan.enforcement_mode, "lima-vm-cgroup-v2");
        assert!(lima_plan.enforced);
        assert_eq!(&lima_plan.args[0..3], &["shell", "forgeway-vm", "--"]);
        assert!(lima_plan.args.contains(&"CPUQuota=100%".to_string()));
        assert!(lima_plan.args.contains(&"MemoryMax=1024M".to_string()));

        // Native macOS -> advisory process heap + thread env hints (NOT OS-enforced)
        let mac_plan =
            build_constrained_command_for_platform("aws-fargate-nano", &cmd, None, "macos", false)
                .unwrap();
        assert_eq!(mac_plan.program, "node");
        assert_eq!(mac_plan.args, vec!["server.js"]);
        assert_eq!(mac_plan.enforcement_mode, "process-heap-and-thread-cap");
        assert!(!mac_plan.enforced);
        assert_eq!(
            mac_plan.env.get("NODE_OPTIONS").map(String::as_str),
            Some("--max-old-space-size=384")
        );
        assert_eq!(
            mac_plan.env.get("UV_THREADPOOL_SIZE").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            mac_plan.env.get("GOMAXPROCS").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            mac_plan.env.get("TOKIO_WORKER_THREADS").map(String::as_str),
            Some("1")
        );

        // Linux without systemd-run -> advisory env hints (NOT OS-enforced)
        let linux_no_systemd =
            build_constrained_command_for_platform("aws-fargate-nano", &cmd, None, "linux", false)
                .unwrap();
        assert_eq!(
            linux_no_systemd.enforcement_mode,
            "process-heap-and-thread-cap"
        );
        assert!(!linux_no_systemd.enforced);
    }

    #[test]
    fn builds_emulated_target_spec_with_oom_safety_and_utilization() {
        let safe = build_emulated_target_spec(
            "aws-fargate-nano",
            Some("process-heap-and-thread-cap"),
            197.0,
        )
        .unwrap();
        assert_eq!(safe.preset_name, "aws-fargate-nano");
        assert_eq!(safe.target_ram_mb, 512);
        assert!(!safe.enforced);
        assert!(safe.oom_safe);
        assert!((safe.memory_utilization_pct - 38.48).abs() < 0.05);

        let risky =
            build_emulated_target_spec("vercel-fn-512", Some("linux-cgroup-v2"), 465.0).unwrap();
        assert!(risky.enforced);
        assert!(!risky.oom_safe);
        assert!(risky.memory_utilization_pct > 90.0);

        let lima =
            build_emulated_target_spec("aws-t4g-micro", Some("lima-vm-cgroup-v2"), 256.0).unwrap();
        assert!(lima.enforced);
        assert!(lima.oom_safe);

        let unconstrained =
            build_emulated_target_spec("aws-t4g-micro", Some("host-unconstrained"), 200.0).unwrap();
        assert!(!unconstrained.enforced);
    }

    #[test]
    fn parses_proc_and_ps_process_metrics() {
        assert_eq!(parse_ps_rss_kib_to_mb("  131072 \n"), Some(128.0));
        assert_eq!(parse_ps_rss_kib_to_mb("0"), None);
        assert_eq!(parse_ps_rss_kib_to_mb(""), None);

        let proc_status = "Name:\tnode\nVmPeak:\t  524288 kB\nVmRSS:\t  201728 kB\n";
        assert_eq!(parse_proc_status_rss_mb(proc_status), Some(197.0));

        let proc_stat =
            "1234 (my (app) worker) S 1 1234 1234 0 -1 4194304 100 0 0 0 250 50 0 0 20 0 4";
        assert_eq!(parse_proc_stat_cpu_ticks(proc_stat), Some(300));

        assert!((parse_ps_time_secs("0:01.25").unwrap() - 1.25).abs() < 1e-6);
        assert!((parse_ps_time_secs("01:02:03").unwrap() - 3723.0).abs() < 1e-6);
        assert!((parse_ps_time_secs("1-00:01:00.50").unwrap() - 86460.5).abs() < 1e-6);
        assert_eq!(parse_ps_time_secs(""), None);
    }

    #[test]
    fn sample_process_rss_and_cpu_work_for_current_process() {
        let pid = std::process::id();
        let rss_mb = sample_process_rss_mb(pid).expect("current process RSS should be measurable");
        assert!(rss_mb.is_finite() && rss_mb > 0.0, "got rss_mb={rss_mb}");

        let cpu_secs =
            sample_process_cpu_secs(pid).expect("current process CPU time should be measurable");
        assert!(
            cpu_secs.is_finite() && cpu_secs >= 0.0,
            "got cpu_secs={cpu_secs}"
        );

        assert_eq!(sample_process_rss_mb(0), None);
        assert_eq!(sample_process_cpu_secs(0), None);
    }

    #[test]
    fn aws_cloud_edge_classifier_prefers_cloudfront_over_local_probe() {
        let local_edge = AwsEdgeTelemetry {
            cloudfront_detected: false,
            http3_advertised: false,
            edge_pops: vec![],
            cache_hits: 0,
            cache_misses: 0,
            cache_hit_rate_pct: 0.0,
            cold_start_ms: Some(35.0),
            warm_p50_ms: Some(8.3),
            runtime_platform: Some("local".to_string()),
            runtime_region: None,
            db_health_latency_ms: Some(5.0),
        };
        let aws_edge = AwsEdgeTelemetry {
            cloudfront_detected: true,
            http3_advertised: true,
            edge_pops: vec!["LAX54-P12".to_string()],
            cache_hits: 0,
            cache_misses: 36,
            cache_hit_rate_pct: 0.0,
            cold_start_ms: Some(2239.1),
            warm_p50_ms: Some(767.1),
            runtime_platform: Some("aws-lambda".to_string()),
            runtime_region: Some("eu-central-1".to_string()),
            db_health_latency_ms: Some(34.0),
        };
        assert!(!is_aws_cloud_edge(&local_edge));
        assert!(is_aws_cloud_edge(&aws_edge));
    }

    #[test]
    fn statistical_noise_floor_downgrades_raw_p99_jitter_false_positive_and_keeps_real_blocks() {
        let hw = HostHardwareProfile {
            hostname: "ci-runner".to_string(),
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            cpu_model: "AMD EPYC".to_string(),
            physical_cores: 2,
            logical_cores: 4,
            total_ram_gib: 16.0,
            available_ram_gib: 12.0,
            disk_total_gib: 100.0,
            disk_free_gib: 50.0,
            load_avg_1m: 1.0,
            load_avg_5m: 1.0,
            load_avg_15m: 1.0,
            compute_power_index: 0.6,
            machine_tier: "ci-runner".to_string(),
        };
        let make_wl = |label: &str, p99_ms: f64, cand_status: u16| WorkloadProfile {
            label: label.to_string(),
            origin: "http://127.0.0.1:8080".to_string(),
            total_requests: 12,
            total_errors: if cand_status >= 500 { 12 } else { 0 },
            error_rate: if cand_status >= 500 { 1.0 } else { 0.0 },
            p50_ms: 40.0,
            p95_ms: p99_ms,
            p99_ms,
            max_ms: p99_ms,
            throughput_rps: 20.0,
            peak_rss_mb: 2.3,
            estimated_cpu_cores_used: 0.2,
            sql_queries_total: 0,
            endpoints: vec![EndpointLatencyStats {
                method: "GET".to_string(),
                path: "/fizzbuzz".to_string(),
                requests: 12,
                errors: if cand_status >= 500 { 12 } else { 0 },
                status_codes: BTreeMap::from([(cand_status, 12)]),
                min_ms: 10.0,
                p50_ms: 40.0,
                p90_ms: p99_ms,
                p95_ms: p99_ms,
                p99_ms,
                max_ms: p99_ms,
                rps: 20.0,
                avg_bytes: 64,
                baseline_status: Some(200),
                candidate_status: Some(cand_status),
                body_changed: false,
                json_diff_summary: None,
            }],
            cpu_profile: None,
            aws_edge_metrics: None,
        };

        // 1. Raw p99 jitter within paired A-B-B-A noise floor -> downgraded to non-blocking review_perf.
        let mut noisy = build_feature_comparison_profile(
            "fizzbuzz-node",
            "fix-restore-node-fizzbuzz",
            "HEAD~2",
            "HEAD",
            Some(33),
            hw.clone(),
            None,
            None,
            make_wl("base", 170.0, 200),
            make_wl("cand", 257.5, 200),
            vec![],
            None,
            true,
        );
        assert_eq!(noisy.delta.verdict, "blocked_regression");
        noisy.statistical_comparison = Some(fw_protocol::StatisticalComparisonReport {
            schedule: "paired_abba_sprt".to_string(),
            confidence_level: 0.99,
            abba_quartets_completed: 3,
            baseline_samples: 12,
            candidate_samples: 12,
            hodges_lehmann_p50_shift_ms: 15.0,
            p50_ci_low_ms: -49.0,
            p50_ci_high_ms: 137.0,
            p95_shift_ms: 81.6,
            p95_ci_low_ms: -48.8,
            p95_ci_high_ms: 129.44,
            mann_whitney_u: 64.0,
            mann_whitney_p_value: 0.6625,
            cliffs_delta: 0.11,
            sprt_log_likelihood_ratio: 0.2,
            sprt_decision: "inconclusive".to_string(),
            early_stopped: false,
            n_plus_one_endpoints: vec![],
            endpoints: vec![],
            summary: "Within host noise floor".to_string(),
        });
        reconcile_verdict_with_statistical_confidence(&mut noisy);
        assert_eq!(noisy.delta.verdict, "review_perf");
        assert_eq!(noisy.delta.endpoints_regressed, 0);
        assert!(noisy.delta.failure_reasons.is_empty());

        // 2. Real statistically significant regression stays blocked_regression.
        let mut real_reg = build_feature_comparison_profile(
            "fizzbuzz-node",
            "slow-regression",
            "HEAD~1",
            "HEAD",
            Some(33),
            hw.clone(),
            None,
            None,
            make_wl("base", 100.0, 200),
            make_wl("cand", 260.0, 200),
            vec![],
            None,
            true,
        );
        real_reg.statistical_comparison = Some(fw_protocol::StatisticalComparisonReport {
            schedule: "paired_abba_sprt".to_string(),
            confidence_level: 0.99,
            abba_quartets_completed: 3,
            baseline_samples: 12,
            candidate_samples: 12,
            hodges_lehmann_p50_shift_ms: 140.0,
            p50_ci_low_ms: 110.0,
            p50_ci_high_ms: 170.0,
            p95_shift_ms: 155.0,
            p95_ci_low_ms: 125.0,
            p95_ci_high_ms: 185.0,
            mann_whitney_u: 0.0,
            mann_whitney_p_value: 0.0001,
            cliffs_delta: 1.0,
            sprt_log_likelihood_ratio: 12.0,
            sprt_decision: "reject_regression".to_string(),
            early_stopped: true,
            n_plus_one_endpoints: vec![],
            endpoints: vec![],
            summary: "Confirmed latency regression".to_string(),
        });
        reconcile_verdict_with_statistical_confidence(&mut real_reg);
        assert_eq!(real_reg.delta.verdict, "blocked_regression");

        // 3. HTTP 5xx regression stays blocked_regression even if latency stats are inconclusive.
        let mut http_err = build_feature_comparison_profile(
            "fizzbuzz-node",
            "http-500",
            "HEAD~1",
            "HEAD",
            Some(33),
            hw,
            None,
            None,
            make_wl("base", 100.0, 200),
            make_wl("cand", 260.0, 500),
            vec![],
            None,
            true,
        );
        http_err.statistical_comparison = noisy.statistical_comparison.clone();
        reconcile_verdict_with_statistical_confidence(&mut http_err);
        assert_eq!(http_err.delta.verdict, "blocked_regression");
    }
}
