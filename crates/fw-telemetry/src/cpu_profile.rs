//! Low-overhead sampling CPU profile parser and baseline-vs-candidate diff engine.
//!
//! Parses V8 Inspector / Node.js `--cpu-prof` `.cpuprofile` JSON outputs into normalized
//! [`CpuProfileSummary`] records with recursion-safe `self_ms` and `total_ms` attribution,
//! worktree-relative file paths, category classification (`app`, `dependency`, `runtime`, `gc`),
//! and A/B function-level regression diffs ([`CpuProfileDelta`]).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use fw_protocol::{CpuProfileDelta, CpuProfileSummary, FunctionSample};
use serde::Deserialize;

use crate::TelemetryError;

const MAX_HOT_FUNCTIONS: usize = 25;
const MAX_DIFF_FUNCTIONS: usize = 12;

#[derive(Debug, Deserialize)]
struct V8CpuProfile {
    #[serde(default)]
    nodes: Vec<V8ProfileNode>,
    #[serde(default, rename = "startTime")]
    start_time: f64,
    #[serde(default, rename = "endTime")]
    end_time: f64,
    #[serde(default)]
    samples: Vec<u32>,
    #[serde(default, rename = "timeDeltas")]
    time_deltas: Vec<f64>,
}

#[derive(Debug, Deserialize)]
struct V8ProfileNode {
    id: u32,
    #[serde(rename = "callFrame")]
    call_frame: V8CallFrame,
    #[serde(default, rename = "hitCount")]
    hit_count: u64,
    #[serde(default)]
    children: Vec<u32>,
}

#[derive(Debug, Deserialize)]
struct V8CallFrame {
    #[serde(default, rename = "functionName")]
    function_name: String,
    #[serde(default)]
    url: String,
    #[serde(default, rename = "lineNumber")]
    line_number: i64,
}

fn round2(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    (v * 100.0).round() / 100.0
}

fn normalize_url_and_category(
    raw_url: &str,
    fn_name: &str,
    strip_root: Option<&Path>,
) -> (Option<String>, Option<String>, &'static str) {
    let trimmed_fn = fn_name.trim();
    if trimmed_fn == "(garbage collector)" {
        return (None, Some("v8".to_string()), "gc");
    }
    if trimmed_fn.starts_with('(') && trimmed_fn.ends_with(')') {
        return (None, Some("v8".to_string()), "runtime");
    }

    let cleaned = raw_url
        .trim()
        .strip_prefix("file://")
        .unwrap_or(raw_url.trim());

    if cleaned.is_empty() || cleaned.starts_with("node:") || cleaned.starts_with("internal/") {
        let module = cleaned
            .strip_prefix("node:")
            .map(|m| m.to_string())
            .or_else(|| {
                if cleaned.is_empty() {
                    Some("v8".to_string())
                } else {
                    Some(cleaned.to_string())
                }
            });
        return (
            if cleaned.is_empty() {
                None
            } else {
                Some(cleaned.to_string())
            },
            module,
            "runtime",
        );
    }

    // Strip worktree / workspace root prefix so baseline and candidate forks diff cleanly.
    let mut rel = cleaned.to_string();
    if let Some(root) = strip_root {
        let root_str = root.to_string_lossy();
        let root_trimmed = root_str.trim_end_matches('/');
        if let Some(rest) = rel.strip_prefix(root_trimmed) {
            rel = rest.trim_start_matches('/').to_string();
        }
        if let Ok(canon) = std::fs::canonicalize(root) {
            let canon_str = canon.to_string_lossy();
            let canon_trimmed = canon_str.trim_end_matches('/');
            if let Some(rest) = rel.strip_prefix(canon_trimmed) {
                rel = rest.trim_start_matches('/').to_string();
            }
        }
    }
    if let Some(rest) = rel.strip_prefix("/workspace/") {
        rel = rest.to_string();
    }

    if let Some(idx) = rel.find("node_modules/") {
        let after = &rel[idx + "node_modules/".len()..];
        let pkg = if after.starts_with('@') {
            let mut parts = after.split('/');
            match (parts.next(), parts.next()) {
                (Some(scope), Some(name)) => format!("{scope}/{name}"),
                _ => after.to_string(),
            }
        } else {
            after.split('/').next().unwrap_or(after).to_string()
        };
        return (Some(rel[idx..].to_string()), Some(pkg), "dependency");
    }

    let module = rel
        .split('/')
        .next()
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    (Some(rel), module, "app")
}

#[derive(Debug, Default)]
struct FunctionAccum {
    symbol: String,
    module: Option<String>,
    file: Option<String>,
    line: Option<u32>,
    category: &'static str,
    self_us: f64,
    total_us: f64,
    samples: u64,
}

/// Parses a V8 `.cpuprofile` JSON byte slice into a normalized [`CpuProfileSummary`].
///
/// Ignores `(idle)` and `(root)` frames from active CPU totals so `self_pct` / `total_pct`
/// reflect real CPU time spent executing JavaScript, dependencies, runtime, and GC.
pub fn parse_v8_cpuprofile_json(
    raw: &[u8],
    strip_root: Option<&Path>,
) -> Result<CpuProfileSummary, TelemetryError> {
    let prof: V8CpuProfile = serde_json::from_slice(raw)
        .map_err(|e| TelemetryError::InvalidPayload(format!("invalid V8 .cpuprofile JSON: {e}")))?;

    if prof.nodes.is_empty() {
        return Err(TelemetryError::InvalidPayload(
            "V8 .cpuprofile contains no call-tree nodes".to_string(),
        ));
    }

    let mut node_by_id: HashMap<u32, &V8ProfileNode> = HashMap::with_capacity(prof.nodes.len());
    let mut parent_by_id: HashMap<u32, u32> = HashMap::with_capacity(prof.nodes.len());
    for node in &prof.nodes {
        node_by_id.insert(node.id, node);
        for &child_id in &node.children {
            parent_by_id.insert(child_id, node.id);
        }
    }

    // Build per-node self microseconds & sample counts from (samples, timeDeltas) or fallback hitCount.
    let mut node_self_us: HashMap<u32, f64> = HashMap::new();
    let mut node_samples: HashMap<u32, u64> = HashMap::new();

    if !prof.samples.is_empty() {
        let mut positive_deltas: Vec<f64> = prof
            .time_deltas
            .iter()
            .copied()
            .filter(|d| d.is_finite() && *d > 0.0)
            .collect();
        let fallback_delta_us = if !positive_deltas.is_empty() {
            positive_deltas.sort_by(|a, b| a.total_cmp(b));
            positive_deltas[positive_deltas.len() / 2]
        } else {
            1000.0
        };

        for (i, &node_id) in prof.samples.iter().enumerate() {
            // In V8 cpuprofile format, timeDeltas[i] is elapsed microseconds between sample i-1 and i
            // (so timeDeltas[i+1] or fallback attributes time spent in sample i; using timeDeltas[i]
            // clamped >= 0 gives exact sum matching profile duration).
            let delta_us = prof
                .time_deltas
                .get(i)
                .copied()
                .filter(|d| d.is_finite() && *d > 0.0)
                .unwrap_or(fallback_delta_us);
            *node_self_us.entry(node_id).or_insert(0.0) += delta_us;
            *node_samples.entry(node_id).or_insert(0) += 1;
        }
    } else {
        let total_hits: u64 = prof.nodes.iter().map(|n| n.hit_count).sum();
        let span_us = (prof.end_time - prof.start_time).max(0.0);
        let us_per_hit = if total_hits > 0 && span_us > 0.0 {
            span_us / (total_hits as f64)
        } else {
            1000.0
        };
        for node in &prof.nodes {
            if node.hit_count > 0 {
                node_self_us.insert(node.id, (node.hit_count as f64) * us_per_hit);
                node_samples.insert(node.id, node.hit_count);
            }
        }
    }

    // Aggregate per canonical function key (symbol + normalized file + line), walking up parent chains
    // with a per-sample visited-key set so recursive functions never double-count total_ms.
    let mut agg: BTreeMap<String, FunctionAccum> = BTreeMap::new();
    let mut total_active_us = 0.0_f64;
    let mut total_active_samples = 0_u64;
    let mut gc_us = 0.0_f64;

    struct CachedNodeMeta {
        key: String,
        symbol: String,
        module: Option<String>,
        file: Option<String>,
        line: Option<u32>,
        category: &'static str,
        is_ignored: bool,
    }

    let mut key_cache: HashMap<u32, CachedNodeMeta> = HashMap::with_capacity(prof.nodes.len());

    for node in &prof.nodes {
        let raw_fn = node.call_frame.function_name.trim();
        let symbol = if raw_fn.is_empty() {
            "(anonymous)".to_string()
        } else {
            raw_fn.to_string()
        };
        let is_ignored = matches!(symbol.as_str(), "(idle)" | "(root)");
        let (file, module, category) =
            normalize_url_and_category(&node.call_frame.url, &symbol, strip_root);
        let line = if node.call_frame.line_number >= 0 {
            Some((node.call_frame.line_number + 1) as u32)
        } else {
            None
        };
        let key = format!(
            "{}@{}:{}",
            symbol,
            file.as_deref().unwrap_or(""),
            line.map(|l| l.to_string()).unwrap_or_default()
        );
        key_cache.insert(
            node.id,
            CachedNodeMeta {
                key,
                symbol,
                module,
                file,
                line,
                category,
                is_ignored,
            },
        );
    }

    for (&leaf_id, &self_us) in &node_self_us {
        let Some(meta) = key_cache.get(&leaf_id) else {
            continue;
        };
        if meta.is_ignored {
            continue;
        }
        let samples = node_samples.get(&leaf_id).copied().unwrap_or(1);
        total_active_us += self_us;
        total_active_samples += samples;
        if meta.category == "gc" {
            gc_us += self_us;
        }

        let entry = agg
            .entry(meta.key.clone())
            .or_insert_with(|| FunctionAccum {
                symbol: meta.symbol.clone(),
                module: meta.module.clone(),
                file: meta.file.clone(),
                line: meta.line,
                category: meta.category,
                self_us: 0.0,
                total_us: 0.0,
                samples: 0,
            });
        entry.self_us += self_us;
        entry.samples += samples;

        // Attribute total_us up the ancestor stack (recursion-safe via visited_keys).
        let mut visited_keys: HashSet<&str> = HashSet::new();
        let mut cursor = Some(leaf_id);
        let mut guard = 0usize;
        while let Some(cid) = cursor {
            guard += 1;
            if guard > 512 {
                break;
            }
            if let Some(anc_meta) = key_cache.get(&cid) {
                if !anc_meta.is_ignored && visited_keys.insert(anc_meta.key.as_str()) {
                    let anc = agg
                        .entry(anc_meta.key.clone())
                        .or_insert_with(|| FunctionAccum {
                            symbol: anc_meta.symbol.clone(),
                            module: anc_meta.module.clone(),
                            file: anc_meta.file.clone(),
                            line: anc_meta.line,
                            category: anc_meta.category,
                            self_us: 0.0,
                            total_us: 0.0,
                            samples: 0,
                        });
                    anc.total_us += self_us;
                }
            }
            cursor = parent_by_id.get(&cid).copied();
        }
    }

    let total_cpu_ms = round2(total_active_us / 1000.0);
    let gc_ms = round2(gc_us / 1000.0);

    let sample_rate_hz = if total_active_samples > 0 && total_active_us > 0.0 {
        let avg_us = total_active_us / (total_active_samples as f64);
        if avg_us > 0.0 {
            ((1_000_000.0 / avg_us).round() as u32).clamp(10, 10_000)
        } else {
            1000
        }
    } else {
        1000
    };

    let denom_us = total_active_us.max(1.0);
    let mut hot_functions: Vec<FunctionSample> = agg
        .into_values()
        .filter(|a| a.symbol != "(program)" || a.self_us / denom_us >= 0.05)
        .map(|a| FunctionSample {
            symbol: a.symbol,
            module: a.module,
            file: a.file,
            line: a.line,
            category: a.category.to_string(),
            self_ms: round2(a.self_us / 1000.0),
            total_ms: round2(a.total_us / 1000.0),
            self_pct: round2((a.self_us / denom_us) * 100.0),
            total_pct: round2((a.total_us / denom_us) * 100.0),
            samples: a.samples,
            baseline_self_ms: None,
            candidate_self_ms: None,
            delta_self_ms: None,
            delta_total_ms: None,
            delta_pct: None,
        })
        .collect();

    hot_functions.sort_by(|a, b| {
        b.self_ms
            .total_cmp(&a.self_ms)
            .then_with(|| b.total_ms.total_cmp(&a.total_ms))
            .then_with(|| a.symbol.cmp(&b.symbol))
    });
    hot_functions.truncate(MAX_HOT_FUNCTIONS);

    Ok(CpuProfileSummary {
        sampler: "v8-cpuprof".to_string(),
        sample_rate_hz,
        total_samples: total_active_samples,
        total_cpu_ms,
        gc_ms,
        overhead_pct: Some(1.0),
        hot_functions,
    })
}

/// Parses a single `.cpuprofile` file on disk.
pub fn parse_v8_cpuprofile_file(
    path: &Path,
    strip_root: Option<&Path>,
) -> Result<CpuProfileSummary, TelemetryError> {
    let raw = std::fs::read(path)?;
    parse_v8_cpuprofile_json(&raw, strip_root)
}

/// Finds and parses the largest/newest `.cpuprofile` file generated inside `dir`.
pub fn parse_latest_v8_cpuprofile_in_dir(
    dir: &Path,
    strip_root: Option<&Path>,
) -> Result<Option<CpuProfileSummary>, TelemetryError> {
    if !dir.exists() {
        return Ok(None);
    }
    let mut candidates: Vec<(u64, std::path::PathBuf)> = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) == Some("cpuprofile") {
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            if size > 0 {
                candidates.push((size, p));
            }
        }
    }
    // Prefer the largest profile (main app server worker over short-lived npm wrapper processes).
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    for (_, path) in candidates {
        if let Ok(summary) = parse_v8_cpuprofile_file(&path, strip_root) {
            if summary.total_samples > 0 || !summary.hot_functions.is_empty() {
                return Ok(Some(summary));
            }
        }
    }
    Ok(None)
}

fn fn_match_key(f: &FunctionSample) -> String {
    format!(
        "{}@{}",
        f.symbol,
        f.file
            .as_deref()
            .unwrap_or(f.module.as_deref().unwrap_or(""))
    )
}

/// Computes a baseline-vs-candidate function-level CPU diff highlighting top regressions and wins.
pub fn diff_cpu_profiles(
    baseline: &CpuProfileSummary,
    candidate: &CpuProfileSummary,
) -> CpuProfileDelta {
    let mut base_map: BTreeMap<String, &FunctionSample> = BTreeMap::new();
    for f in &baseline.hot_functions {
        base_map.insert(fn_match_key(f), f);
    }

    let mut cand_map: BTreeMap<String, &FunctionSample> = BTreeMap::new();
    for f in &candidate.hot_functions {
        cand_map.insert(fn_match_key(f), f);
    }

    let mut all_keys: HashSet<String> = HashSet::new();
    all_keys.extend(base_map.keys().cloned());
    all_keys.extend(cand_map.keys().cloned());

    let mut regressed = Vec::new();
    let mut improved = Vec::new();

    for key in all_keys {
        let base = base_map.get(&key).copied();
        let cand = cand_map.get(&key).copied();
        let b_self = base.map(|f| f.self_ms).unwrap_or(0.0);
        let c_self = cand.map(|f| f.self_ms).unwrap_or(0.0);
        let b_total = base.map(|f| f.total_ms).unwrap_or(0.0);
        let c_total = cand.map(|f| f.total_ms).unwrap_or(0.0);
        let delta_self = round2(c_self - b_self);
        let delta_total = round2(c_total - b_total);
        if delta_self.abs() < 0.1 && delta_total.abs() < 0.1 {
            continue;
        }
        let delta_pct = if b_self > 0.05 {
            round2(((c_self - b_self) / b_self) * 100.0)
        } else if c_self > 0.05 {
            100.0
        } else {
            0.0
        };

        let ref_fn = cand.or(base).expect("key exists in at least one map");
        let item = FunctionSample {
            symbol: ref_fn.symbol.clone(),
            module: ref_fn.module.clone(),
            file: ref_fn.file.clone(),
            line: ref_fn.line,
            category: ref_fn.category.clone(),
            self_ms: c_self,
            total_ms: c_total,
            self_pct: cand.map(|f| f.self_pct).unwrap_or(0.0),
            total_pct: cand.map(|f| f.total_pct).unwrap_or(0.0),
            samples: cand.map(|f| f.samples).unwrap_or(0),
            baseline_self_ms: Some(b_self),
            candidate_self_ms: Some(c_self),
            delta_self_ms: Some(delta_self),
            delta_total_ms: Some(delta_total),
            delta_pct: Some(delta_pct),
        };

        if delta_self > 0.0 {
            regressed.push(item);
        } else if delta_self < 0.0 {
            improved.push(item);
        }
    }

    regressed.sort_by(|a, b| {
        b.delta_self_ms
            .unwrap_or(0.0)
            .total_cmp(&a.delta_self_ms.unwrap_or(0.0))
            .then_with(|| a.symbol.cmp(&b.symbol))
    });
    regressed.truncate(MAX_DIFF_FUNCTIONS);

    improved.sort_by(|a, b| {
        a.delta_self_ms
            .unwrap_or(0.0)
            .total_cmp(&b.delta_self_ms.unwrap_or(0.0))
            .then_with(|| a.symbol.cmp(&b.symbol))
    });
    improved.truncate(MAX_DIFF_FUNCTIONS);

    let delta_cpu_ms = round2(candidate.total_cpu_ms - baseline.total_cpu_ms);
    let delta_pct = if baseline.total_cpu_ms > 0.05 {
        round2((delta_cpu_ms / baseline.total_cpu_ms) * 100.0)
    } else {
        0.0
    };

    CpuProfileDelta {
        baseline_cpu_ms: baseline.total_cpu_ms,
        candidate_cpu_ms: candidate.total_cpu_ms,
        delta_cpu_ms,
        delta_pct,
        gc_delta_ms: round2(candidate.gc_ms - baseline.gc_ms),
        top_regressed: regressed,
        top_improved: improved,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_v8_cpuprofile_with_recursion_safe_totals_and_diffs_baseline_vs_candidate() {
        let base_json = json!({
            "nodes": [
                { "id": 1, "callFrame": { "functionName": "(root)", "url": "", "lineNumber": -1 }, "children": [2, 5, 6] },
                { "id": 2, "callFrame": { "functionName": "loadMarketScan", "url": "file:///repo/src/lib/listingData.ts", "lineNumber": 41 }, "children": [3] },
                { "id": 3, "callFrame": { "functionName": "rankListings", "url": "file:///repo/src/lib/listingData.ts", "lineNumber": 88 }, "children": [4] },
                { "id": 4, "callFrame": { "functionName": "rankListings", "url": "file:///repo/src/lib/listingData.ts", "lineNumber": 88 }, "children": [] },
                { "id": 5, "callFrame": { "functionName": "(garbage collector)", "url": "", "lineNumber": -1 }, "children": [] },
                { "id": 6, "callFrame": { "functionName": "(idle)", "url": "", "lineNumber": -1 }, "children": [] }
            ],
            "startTime": 0,
            "endTime": 100000,
            "samples": [2, 3, 4, 5, 6],
            "timeDeltas": [2000, 3000, 5000, 1000, 50000]
        });

        let base = parse_v8_cpuprofile_json(
            &serde_json::to_vec(&base_json).unwrap(),
            Some(Path::new("/repo")),
        )
        .expect("parse base cpuprofile");

        // Active time excludes (idle) = 2 + 3 + 5 + 1 = 11.0 ms
        assert_eq!(base.total_cpu_ms, 11.0);
        assert_eq!(base.gc_ms, 1.0);
        assert_eq!(base.total_samples, 4);

        let rank = base
            .hot_functions
            .iter()
            .find(|f| f.symbol == "rankListings")
            .expect("rankListings present");
        assert_eq!(rank.file.as_deref(), Some("src/lib/listingData.ts"));
        assert_eq!(rank.line, Some(89));
        assert_eq!(rank.category, "app");
        // Recursive node 4 (5ms) + node 3 (3ms): self = 8.0ms, total = 8.0ms (NOT 13.0ms!)
        assert_eq!(rank.self_ms, 8.0);
        assert_eq!(rank.total_ms, 8.0);

        let load = base
            .hot_functions
            .iter()
            .find(|f| f.symbol == "loadMarketScan")
            .expect("loadMarketScan present");
        assert_eq!(load.self_ms, 2.0);
        assert_eq!(load.total_ms, 10.0);

        // Candidate regresses rankListings from 8ms -> 28ms
        let cand_json = json!({
            "nodes": [
                { "id": 1, "callFrame": { "functionName": "(root)", "url": "", "lineNumber": -1 }, "children": [2] },
                { "id": 2, "callFrame": { "functionName": "loadMarketScan", "url": "file:///repo-cand/src/lib/listingData.ts", "lineNumber": 41 }, "children": [3] },
                { "id": 3, "callFrame": { "functionName": "rankListings", "url": "file:///repo-cand/src/lib/listingData.ts", "lineNumber": 88 }, "children": [] }
            ],
            "startTime": 0,
            "endTime": 35000,
            "samples": [2, 3],
            "timeDeltas": [2000, 28000]
        });
        let cand = parse_v8_cpuprofile_json(
            &serde_json::to_vec(&cand_json).unwrap(),
            Some(Path::new("/repo-cand")),
        )
        .expect("parse cand cpuprofile");

        let diff = diff_cpu_profiles(&base, &cand);
        assert_eq!(diff.delta_cpu_ms, 19.0);
        assert_eq!(diff.top_regressed[0].symbol, "rankListings");
        assert_eq!(diff.top_regressed[0].baseline_self_ms, Some(8.0));
        assert_eq!(diff.top_regressed[0].candidate_self_ms, Some(28.0));
        assert_eq!(diff.top_regressed[0].delta_self_ms, Some(20.0));
    }
}
