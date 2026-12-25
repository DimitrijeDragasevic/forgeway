//! Declarative Mathematical Invariants Evaluator (`[[invariants]]` in `forgeway.toml`).
//!
//! Evaluates three composable invariant families in Plane 1:
//! 1. **Read-Only SQL Predicates (`sql`)**: Checked directly against the candidate SQLite or PostgreSQL fork.
//! 2. **Bounded CEL Expressions (`cel`)**: Checked via `fw_drift::evaluate_cel_expression` over
//!    route exchanges, SQL trace counts, workload latencies, and post-state DB diffs.
//! 3. **Hermetic Fuel-Metered WebAssembly Checks (`wasm_module` + `wasm_sha256`)**: Verified
//!    fail-closed by SHA-256 and executed via `fw_drift::execute_wasm_check` (`#![forbid(unsafe_code)]`).
//!
//! Enforces **non-vacuity** by default: any invariant with `0` evaluations fails closed unless
//! `allow_vacuous = true` is explicitly configured.

use std::fs;
use std::path::Path;

use fw_drift::{
    evaluate_cel_expression, execute_wasm_check, WasmExtensionManifest, DEFAULT_WASM_MAX_FUEL,
};
use fw_protocol::{
    DbPostStateDiffReport, FeatureComparisonProfile, InvariantOutcome, InvariantRuleConfig,
    InvariantVerificationReport, ProtocolError, TriForkProofReport,
};
use fw_replay::evaluate_sql_invariant_async;
use serde_json::{json, Value};

use crate::confine_config_path_within_root;

/// Normalizes an optional route filter (`"POST /api/orders"` or `"/api/orders"`) into
/// `(Option<uppercase_method>, clean_path_without_query)`.
fn parse_route_filter(raw: &str) -> (Option<String>, String) {
    let trimmed = raw.trim();
    if let Some((m, p)) = trimmed.split_once(char::is_whitespace) {
        let path_clean = p.trim().split('?').next().unwrap_or("").trim().to_string();
        (Some(m.trim().to_ascii_uppercase()), path_clean)
    } else {
        let path_clean = trimmed.split('?').next().unwrap_or("").trim().to_string();
        (None, path_clean)
    }
}

fn route_matches(filter: &str, method: &str, path: &str) -> bool {
    let (want_method, want_path) = parse_route_filter(filter);
    if let Some(ref wm) = want_method {
        if !method.trim().eq_ignore_ascii_case(wm) {
            return false;
        }
    }
    let clean_actual = path.trim().split('?').next().unwrap_or("").trim();
    if want_path.ends_with('*') {
        let prefix = want_path.trim_end_matches('*');
        clean_actual.starts_with(prefix)
    } else {
        clean_actual == want_path
    }
}

fn build_evaluation_documents(
    rule: &InvariantRuleConfig,
    profile: &FeatureComparisonProfile,
    tri_fork: Option<&TriForkProofReport>,
    db_diff: Option<&DbPostStateDiffReport>,
) -> Vec<Value> {
    let cand_wl = &profile.candidate_workload;
    let base_wl = &profile.baseline_workload;
    let total_reqs = cand_wl.total_requests.max(1);
    let avg_sql_per_req = (cand_wl.sql_queries_total as f64) / (total_reqs as f64);

    let db_diff_json = match db_diff {
        Some(d) => json!({
            "engine": d.engine,
            "tables_checked": d.tables_checked,
            "tables_changed": d.tables_changed,
            "foreign_key_violations": d.foreign_key_violations,
            "integrity_ok": d.integrity_ok,
            "passed": d.passed,
        }),
        None => json!({
            "tables_checked": 0,
            "tables_changed": 0,
            "foreign_key_violations": 0,
            "integrity_ok": true,
            "passed": true,
        }),
    };

    let workload_json = json!({
        "total_requests": cand_wl.total_requests,
        "total_errors": cand_wl.total_errors,
        "error_rate": cand_wl.error_rate,
        "p50_ms": cand_wl.p50_ms,
        "p95_ms": cand_wl.p95_ms,
        "p99_ms": cand_wl.p99_ms,
        "max_ms": cand_wl.max_ms,
        "throughput_rps": cand_wl.throughput_rps,
        "peak_rss_mb": cand_wl.peak_rss_mb,
        "sql_queries_total": cand_wl.sql_queries_total,
    });
    let baseline_workload_json = json!({
        "total_requests": base_wl.total_requests,
        "total_errors": base_wl.total_errors,
        "error_rate": base_wl.error_rate,
        "p50_ms": base_wl.p50_ms,
        "p95_ms": base_wl.p95_ms,
        "p99_ms": base_wl.p99_ms,
        "peak_rss_mb": base_wl.peak_rss_mb,
        "sql_queries_total": base_wl.sql_queries_total,
    });
    let delta_json = json!({
        "p50_delta_ms": profile.delta.p50_delta_ms,
        "p95_delta_ms": profile.delta.p95_delta_ms,
        "p99_delta_ms": profile.delta.p99_delta_ms,
        "p99_delta_pct": profile.delta.p99_delta_pct,
        "rps_delta_pct": profile.delta.rps_delta_pct,
        "error_rate_delta": profile.delta.error_rate_delta,
        "peak_rss_delta_mb": profile.delta.peak_rss_delta_mb,
        "sql_queries_delta": profile.delta.sql_queries_delta,
    });

    if let Some(route_filter) = rule
        .route
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let mut docs = Vec::new();
        for ep in &cand_wl.endpoints {
            if !route_matches(route_filter, &ep.method, &ep.path) {
                continue;
            }
            let status = ep
                .candidate_status
                .or_else(|| ep.status_codes.keys().next_back().copied())
                .unwrap_or(if ep.errors > 0 { 500 } else { 200 });
            let base_ep = base_wl
                .endpoints
                .iter()
                .find(|b| b.method == ep.method && b.path == ep.path);
            let base_status = ep
                .baseline_status
                .or_else(|| base_ep.and_then(|b| b.status_codes.keys().next().copied()))
                .unwrap_or(200);
            docs.push(json!({
                "request": {
                    "method": ep.method,
                    "path": ep.path,
                },
                "response": {
                    "status": status,
                    "errors": ep.errors,
                    "requests": ep.requests,
                    "p50_ms": ep.p50_ms,
                    "p95_ms": ep.p95_ms,
                    "p99_ms": ep.p99_ms,
                    "body_changed": ep.body_changed,
                },
                "baseline_response": {
                    "status": base_status,
                    "p50_ms": base_ep.map(|b| b.p50_ms).unwrap_or(0.0),
                    "p95_ms": base_ep.map(|b| b.p95_ms).unwrap_or(0.0),
                    "p99_ms": base_ep.map(|b| b.p99_ms).unwrap_or(0.0),
                },
                "trace": {
                    "sql_queries": avg_sql_per_req.ceil() as i64,
                    "sql_queries_per_req": avg_sql_per_req,
                    "total_sql_queries": cand_wl.sql_queries_total,
                },
                "workload": workload_json,
                "baseline_workload": baseline_workload_json,
                "delta": delta_json,
                "db_diff": db_diff_json,
            }));
        }

        // Also match Tri-Fork replay deltas if workload endpoints were empty (e.g., pure replay mode).
        if docs.is_empty() {
            if let Some(tf) = tri_fork {
                for d in &tf.deltas {
                    if route_matches(route_filter, &d.method, &d.path) {
                        let per_ex_sql = if tf.total_exchanges > 0 {
                            (tf.candidate_sql_queries as f64) / (tf.total_exchanges as f64)
                        } else {
                            0.0
                        };
                        docs.push(json!({
                            "request": { "method": d.method, "path": d.path },
                            "response": { "status": d.candidate_status, "errors": usize::from(d.candidate_status >= 500) },
                            "baseline_response": { "status": d.base_status },
                            "trace": {
                                "sql_queries": per_ex_sql.ceil() as i64,
                                "total_sql_queries": tf.candidate_sql_queries,
                            },
                            "workload": workload_json,
                            "baseline_workload": baseline_workload_json,
                            "delta": delta_json,
                            "db_diff": db_diff_json,
                        }));
                    }
                }
            }
        }

        docs
    } else if !cand_wl.endpoints.is_empty() {
        cand_wl
            .endpoints
            .iter()
            .map(|ep| {
                let status = ep
                    .candidate_status
                    .or_else(|| ep.status_codes.keys().next_back().copied())
                    .unwrap_or(if ep.errors > 0 { 500 } else { 200 });
                json!({
                    "request": { "method": ep.method, "path": ep.path },
                    "response": {
                        "status": status,
                        "errors": ep.errors,
                        "requests": ep.requests,
                        "p50_ms": ep.p50_ms,
                        "p95_ms": ep.p95_ms,
                        "p99_ms": ep.p99_ms,
                        "body_changed": ep.body_changed,
                    },
                    "baseline_response": {
                        "status": ep.baseline_status,
                    },
                    "trace": {
                        "sql_queries": avg_sql_per_req.ceil() as i64,
                        "sql_queries_per_req": avg_sql_per_req,
                        "total_sql_queries": cand_wl.sql_queries_total,
                    },
                    "workload": workload_json,
                    "baseline_workload": baseline_workload_json,
                    "delta": delta_json,
                    "db_diff": db_diff_json,
                })
            })
            .collect()
    } else {
        // Global profile-level CEL/Wasm evaluation (require at least one measured test/request/replay unless allow_vacuous).
        let has_evidence = cand_wl.total_requests > 0
            || tri_fork.is_some_and(|t| t.total_exchanges > 0)
            || db_diff.is_some_and(|d| d.tables_checked > 0)
            || profile
                .discovery
                .as_ref()
                .is_some_and(|disc| !disc.measured_test_targets.is_empty());
        if !has_evidence {
            return Vec::new();
        }
        vec![json!({
            "request": { "method": "ALL", "path": "*" },
            "response": {
                "status": if cand_wl.total_errors > 0 { 500 } else { 200 },
                "errors": cand_wl.total_errors,
                "p50_ms": cand_wl.p50_ms,
                "p95_ms": cand_wl.p95_ms,
                "p99_ms": cand_wl.p99_ms,
            },
            "baseline_response": Value::Null,
            "trace": {
                "sql_queries": cand_wl.sql_queries_total,
                "sql_queries_per_req": avg_sql_per_req,
                "total_sql_queries": cand_wl.sql_queries_total,
            },
            "workload": workload_json,
            "baseline_workload": baseline_workload_json,
            "delta": delta_json,
            "db_diff": db_diff_json,
        })]
    }
}

/// Evaluates all `[[invariants]]` configured in `forgeway.toml` against the candidate database,
/// workload traces, and hermetic Wasm runtime.
pub async fn evaluate_configured_invariants_async(
    root_dir: &Path,
    rules: &[InvariantRuleConfig],
    candidate_db: Option<&str>,
    profile: &FeatureComparisonProfile,
    tri_fork: Option<&TriForkProofReport>,
    db_diff: Option<&DbPostStateDiffReport>,
) -> Result<(InvariantVerificationReport, Vec<String>), ProtocolError> {
    let mut outcomes = Vec::with_capacity(rules.len());
    let mut failure_reasons = Vec::new();

    for rule in rules {
        rule.validate()?;
        let has_sql = rule.sql.as_deref().is_some_and(|s| !s.trim().is_empty());
        let has_cel = rule.cel.as_deref().is_some_and(|s| !s.trim().is_empty());
        let has_wasm = rule
            .wasm_module
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());

        let kind = match (has_sql, has_cel, has_wasm) {
            (true, false, false) => "sql",
            (false, true, false) => "cel",
            (false, false, true) => "wasm",
            _ => "composite",
        }
        .to_string();

        let mut total_evals = 0usize;
        let mut sub_vacuous = false;
        let mut sub_failed = false;
        let mut details = Vec::new();

        // 1. SQL Invariant
        if let Some(sql) = rule.sql.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            match candidate_db.map(str::trim).filter(|s| !s.is_empty()) {
                Some(db) => {
                    let sql_out =
                        evaluate_sql_invariant_async(db, &rule.name, sql, rule.allow_vacuous)
                            .await
                            .map_err(|e| {
                                ProtocolError::Operation(format!(
                                    "SQL invariant `{}` error: {e}",
                                    rule.name
                                ))
                            })?;
                    total_evals += sql_out.evaluations;
                    if sql_out.vacuous && !rule.allow_vacuous {
                        sub_vacuous = true;
                        sub_failed = true;
                    }
                    if !sql_out.passed {
                        sub_failed = true;
                    }
                    details.push(sql_out.detail);
                }
                None => {
                    if rule.allow_vacuous {
                        details.push(
                            "SQL invariant skipped (no candidate database configured; allow_vacuous=true)"
                                .to_string(),
                        );
                    } else {
                        sub_vacuous = true;
                        sub_failed = true;
                        details.push(
                            "SQL invariant could not run because no candidate database was provided or discovered (vacuous check failed closed)"
                                .to_string(),
                        );
                    }
                }
            }
        }

        // 2. CEL Invariant
        if let Some(cel_expr) = rule.cel.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let docs = build_evaluation_documents(rule, profile, tri_fork, db_diff);
            if docs.is_empty() {
                if rule.allow_vacuous {
                    details.push(
                        "CEL invariant matched 0 evaluations (allow_vacuous=true)".to_string(),
                    );
                } else {
                    sub_vacuous = true;
                    sub_failed = true;
                    let route_note = rule
                        .route
                        .as_deref()
                        .map(|r| format!(" for route `{r}`"))
                        .unwrap_or_default();
                    details.push(format!(
                        "CEL invariant matched 0 requests{route_note} (vacuous check failed closed)"
                    ));
                }
            } else {
                let mut cel_violations = 0usize;
                for doc in &docs {
                    total_evals += 1;
                    let ok = evaluate_cel_expression(cel_expr, doc).map_err(|e| {
                        ProtocolError::Operation(format!(
                            "CEL invariant `{}` failed to evaluate: {e}",
                            rule.name
                        ))
                    })?;
                    if !ok {
                        cel_violations += 1;
                    }
                }
                if cel_violations > 0 {
                    sub_failed = true;
                    details.push(format!(
                        "CEL predicate `{cel_expr}` failed on {cel_violations}/{} evaluation(s)",
                        docs.len()
                    ));
                } else {
                    details.push(format!(
                        "CEL predicate held across {} evaluation(s)",
                        docs.len()
                    ));
                }
            }
        }

        // 3. Hermetic Wasm Invariant
        if let Some(wasm_rel) = rule
            .wasm_module
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let confined_wasm = confine_config_path_within_root(
                root_dir,
                wasm_rel,
                &format!("invariants[{}].wasm_module", rule.name),
            )
            .map_err(|e| ProtocolError::InvalidConfig(e.to_string()))?;
            let wasm_bytes = fs::read(&confined_wasm).map_err(|e| {
                ProtocolError::Operation(format!(
                    "failed to read Wasm invariant module `{}`: {e}",
                    confined_wasm.display()
                ))
            })?;
            let manifest = WasmExtensionManifest {
                name: rule.name.clone(),
                oci_ref: format!("local://{wasm_rel}"),
                wasm_sha256: rule.wasm_sha256.clone().unwrap_or_default(),
                capabilities: vec!["read_proof_bundle".to_string(), "policy_eval".to_string()],
            };
            let docs = build_evaluation_documents(rule, profile, tri_fork, db_diff);
            if docs.is_empty() {
                if !rule.allow_vacuous {
                    sub_vacuous = true;
                    sub_failed = true;
                    details.push(
                        "Wasm invariant matched 0 evaluations (vacuous check failed closed)"
                            .to_string(),
                    );
                }
            } else {
                let mut wasm_failures = 0usize;
                let mut total_fuel = 0u64;
                for doc in &docs {
                    total_evals += 1;
                    let json_bytes = serde_json::to_vec(doc)
                        .map_err(|e| ProtocolError::Serialization(e.to_string()))?;
                    let out = execute_wasm_check(
                        &manifest,
                        &wasm_bytes,
                        &json_bytes,
                        DEFAULT_WASM_MAX_FUEL,
                    )
                    .map_err(|e| {
                        ProtocolError::Operation(format!(
                            "Wasm invariant `{}` rejected: {e}",
                            rule.name
                        ))
                    })?;
                    total_fuel += out.fuel_consumed;
                    if !out.passed {
                        wasm_failures += 1;
                    }
                }
                if wasm_failures > 0 {
                    sub_failed = true;
                    details.push(format!(
                        "Wasm check failed on {wasm_failures}/{} evaluation(s) (fuel={total_fuel})",
                        docs.len()
                    ));
                } else {
                    details.push(format!(
                        "Wasm check passed across {} evaluation(s) (fuel={total_fuel})",
                        docs.len()
                    ));
                }
            }
        }

        let vacuous = sub_vacuous || (total_evals == 0 && !rule.allow_vacuous);
        let passed = !sub_failed && !vacuous;
        let detail = details.join("; ");
        if !passed {
            failure_reasons.push(format!("Data Invariant `{}` failed: {detail}", rule.name));
        }

        outcomes.push(InvariantOutcome {
            name: rule.name.clone(),
            kind,
            route: rule.route.clone(),
            evaluations: total_evals,
            vacuous,
            passed,
            detail,
        });
    }

    let total_rules = outcomes.len();
    let passed_rules = outcomes.iter().filter(|o| o.passed).count();
    let vacuous_rules = outcomes.iter().filter(|o| o.vacuous).count();
    let failed_rules = total_rules.saturating_sub(passed_rules);
    let passed = failed_rules == 0;

    Ok((
        InvariantVerificationReport {
            total_rules,
            passed_rules,
            failed_rules,
            vacuous_rules,
            outcomes,
            passed,
        },
        failure_reasons,
    ))
}
