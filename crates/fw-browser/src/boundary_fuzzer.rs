//! Headless Chrome CDP Schema-Edge & Nullability Boundary Prober.
//!
//! Generalizes frontend resilience verification to any user application:
//! 1. Synthesizes legal schema-edge API response variants (`empty_collections`,
//!    `null_optional_fields`, `zero_numerics`, `unicode_boundary`) from observed JSON payloads.
//! 2. Renders frontend routes inside isolated Headless Chrome CDP `BrowserContext`s with
//!    network-intercepted boundary stubs (`CdpClient::connect_with_stubs`).
//! 3. Fails if the frontend throws uncaught console/runtime errors, renders an empty mount
//!    container (`#root` / `#app`), or leaks literal `"NaN"`, `"undefined"`, or
//!    `"[object Object]"` into visible DOM text.

use std::collections::BTreeMap;
use std::path::Path;

use fw_protocol::{BrowserBoundaryFinding, BrowserBoundaryProbeReport, BrowserPolicyConfig};
use serde_json::{json, Map, Value};

use crate::cdp::CdpClient;
use crate::supervisor::BrowserSupervisor;
use crate::BrowserError;

/// Produces up to 4 legal schema-edge mutations of a JSON API payload:
/// - `"empty_collections"`: replaces JSON arrays with `[]`,
/// - `"null_optional_fields"`: sets non-ID leaf fields on objects to `null`,
/// - `"zero_numerics"`: sets numbers to `0` (catching `x / count -> NaN` UI bugs),
/// - `"unicode_boundary"`: replaces non-ID strings with multi-byte UTF-8 / empty strings.
pub fn synthesize_boundary_json_mutations(raw_json: &str) -> Vec<(String, String)> {
    let Ok(parsed) = serde_json::from_str::<Value>(raw_json) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for kind in [
        "empty_collections",
        "null_optional_fields",
        "zero_numerics",
        "unicode_boundary",
    ] {
        let mutated = mutate_value(&parsed, kind, None);
        if mutated != parsed {
            if let Ok(serialized) = serde_json::to_string(&mutated) {
                out.push((kind.to_string(), serialized));
            }
        }
    }
    out
}

fn is_protected_id_key(key: Option<&str>) -> bool {
    matches!(key, Some("id" | "uuid" | "key" | "_id"))
}

fn mutate_value(val: &Value, kind: &str, key: Option<&str>) -> Value {
    match val {
        Value::Array(items) => {
            if kind == "empty_collections" {
                Value::Array(Vec::new())
            } else {
                Value::Array(
                    items
                        .iter()
                        .take(3)
                        .map(|el| mutate_value(el, kind, None))
                        .collect(),
                )
            }
        }
        Value::Object(map) => {
            let mut next = Map::new();
            for (k, v) in map {
                if kind == "null_optional_fields"
                    && !is_protected_id_key(Some(k.as_str()))
                    && !v.is_object()
                {
                    next.insert(k.clone(), Value::Null);
                } else {
                    next.insert(k.clone(), mutate_value(v, kind, Some(k.as_str())));
                }
            }
            Value::Object(next)
        }
        Value::Number(_) => {
            if kind == "zero_numerics" && !is_protected_id_key(key) {
                json!(0)
            } else {
                val.clone()
            }
        }
        Value::String(_) => {
            if kind == "unicode_boundary" && !is_protected_id_key(key) {
                json!("Ångström — 🚀")
            } else {
                val.clone()
            }
        }
        _ => val.clone(),
    }
}

/// Strips `<script>...</script>` and `<style>...</style>` blocks and extracts visible text tokens,
/// returning any leaked runtime error tokens (`"NaN"`, `"undefined"`, `"[object Object]"` or `"blank_root"`).
pub fn inspect_dom_for_boundary_leaks(
    dom_html: &str,
    baseline_had_visible_text: bool,
) -> Vec<String> {
    let stripped_scripts = strip_tag_block_case_insensitive(dom_html, "script");
    let stripped_styles = strip_tag_block_case_insensitive(&stripped_scripts, "style");

    // Extract visible text outside HTML `<...>` tags.
    let mut visible = String::with_capacity(stripped_styles.len());
    let mut in_tag = false;
    for ch in stripped_styles.chars() {
        if ch == '<' {
            in_tag = true;
            visible.push(' ');
        } else if ch == '>' {
            in_tag = false;
            visible.push(' ');
        } else if !in_tag {
            visible.push(ch);
        }
    }

    let mut leaks = Vec::new();
    let trimmed_visible = visible.trim();
    if baseline_had_visible_text && trimmed_visible.is_empty() {
        leaks.push("blank_root".to_string());
    }
    if visible.contains("[object Object]") {
        leaks.push("[object Object]".to_string());
    }
    for tok in visible.split(|c: char| {
        c.is_whitespace() || matches!(c, ',' | ';' | ':' | '(' | ')' | '[' | ']' | '/' | '|' | '$')
    }) {
        if tok == "NaN" && !leaks.contains(&"NaN".to_string()) {
            leaks.push("NaN".to_string());
        } else if tok == "undefined" && !leaks.contains(&"undefined".to_string()) {
            leaks.push("undefined".to_string());
        }
    }
    for fatal in ["Uncaught TypeError", "Uncaught ReferenceError"] {
        if visible.contains(fatal) && !leaks.contains(&fatal.to_string()) {
            leaks.push(fatal.to_string());
        }
    }
    leaks
}

fn strip_tag_block_case_insensitive(html: &str, tag_name: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let open_pat = format!("<{tag_name}");
    let close_pat = format!("</{tag_name}>");
    let mut out = String::with_capacity(html.len());
    let mut cursor = 0usize;

    while let Some(rel_start) = lower[cursor..].find(&open_pat) {
        let abs_start = cursor + rel_start;
        out.push_str(&html[cursor..abs_start]);
        if let Some(rel_end) = lower[abs_start..].find(&close_pat) {
            cursor = abs_start + rel_end + close_pat.len();
        } else {
            cursor = html.len();
            break;
        }
    }
    if cursor < html.len() {
        out.push_str(&html[cursor..]);
    }
    out
}

/// Probes `policy.routes` on `target_origin` inside isolated Headless Chrome CDP contexts using
/// schema-edge stubbed API payloads (`api_samples`: `path -> json_body`) plus boundary query params.
pub async fn probe_browser_routes_with_boundary_mutations(
    policy: &BrowserPolicyConfig,
    target_origin: &str,
    api_samples: &BTreeMap<String, String>,
    fixed_epoch_ms: i64,
) -> Result<BrowserBoundaryProbeReport, BrowserError> {
    let routes = if policy.routes.is_empty() {
        vec!["/".to_string()]
    } else {
        policy.routes.clone()
    };

    let explicit_path = policy.binary_path.as_deref().map(Path::new);
    let mut supervisor = BrowserSupervisor::spawn(
        explicit_path,
        (policy.viewport_width, policy.viewport_height),
    )
    .await?;

    let mut findings = Vec::new();
    let mut mutations_tested = 0usize;

    let run_res: Result<(), BrowserError> = async {
        // 1. Capture baseline unmutated DOM on target_origin to know which routes render visible text
        //    and their baseline console error count.
        let mut baseline_policy = policy.clone();
        baseline_policy.routes = routes.clone();
        let base_ctx = supervisor.new_isolated_page().await?;
        let base_captures = {
            let client = CdpClient::connect(&base_ctx.ws_url).await?;
            let _ = client.send_command("Page.bringToFront", json!({})).await;
            client
                .capture_all_routes(target_origin, &baseline_policy, fixed_epoch_ms)
                .await
        };
        let _ = supervisor
            .dispose_browser_context(&base_ctx.browser_context_id)
            .await;
        let base_captures = base_captures?;

        // Build stub variants: if `api_samples` has JSON endpoints, mutate each across the 4 edge kinds;
        // also include a boundary query-string probe (`?limit=0&q=`) even when no API stubs are given.
        type StubMap = BTreeMap<String, (u16, String)>;
        let mut variant_plans: Vec<(String, StubMap, Option<&str>)> = Vec::new();
        for kind in [
            "empty_collections",
            "null_optional_fields",
            "zero_numerics",
            "unicode_boundary",
        ] {
            let mut stubs = BTreeMap::new();
            for (api_path, raw_json) in api_samples {
                for (mk, mutated_body) in synthesize_boundary_json_mutations(raw_json) {
                    if mk == kind {
                        stubs.insert(api_path.clone(), (200, mutated_body));
                    }
                }
            }
            if !stubs.is_empty() {
                variant_plans.push((kind.to_string(), stubs, None));
            }
        }
        variant_plans.push((
            "boundary_query_params".to_string(),
            BTreeMap::new(),
            Some("?limit=0&q="),
        ));

        for (mutation_kind, stubs, query_suffix) in variant_plans {
            mutations_tested += 1;
            let mut probe_policy = policy.clone();
            probe_policy.routes = routes
                .iter()
                .map(|r| match query_suffix {
                    Some(sfx) if !r.contains('?') => format!("{r}{sfx}"),
                    _ => r.clone(),
                })
                .collect();

            let ctx = supervisor.new_isolated_page().await?;
            let captures_res = {
                let client = CdpClient::connect_with_stubs(&ctx.ws_url, stubs).await?;
                let _ = client.send_command("Page.bringToFront", json!({})).await;
                client
                    .capture_all_routes(target_origin, &probe_policy, fixed_epoch_ms)
                    .await
            };
            let _ = supervisor
                .dispose_browser_context(&ctx.browser_context_id)
                .await;
            let captures = captures_res?;

            for (idx, cap) in captures.iter().enumerate() {
                let base_cap = base_captures.get(idx);
                let base_errs = base_cap.map(|b| b.console_errors.len()).unwrap_or(0);
                let added_console_errors = cap.console_errors.len().saturating_sub(base_errs);
                let base_had_text = base_cap
                    .map(|b| !inspect_dom_for_boundary_leaks(&b.dom_html, true).contains(&"blank_root".to_string()))
                    .unwrap_or(false);
                let base_leaks = base_cap
                    .map(|b| inspect_dom_for_boundary_leaks(&b.dom_html, false))
                    .unwrap_or_default();
                let new_leaks: Vec<String> = inspect_dom_for_boundary_leaks(&cap.dom_html, base_had_text)
                    .into_iter()
                    .filter(|tok| !base_leaks.contains(tok))
                    .collect();

                if added_console_errors > 0 || !new_leaks.is_empty() {
                    let mut parts = Vec::new();
                    if added_console_errors > 0 {
                        parts.push(format!(
                            "{added_console_errors} uncaught console/runtime error(s) ({})",
                            cap.console_errors.first().cloned().unwrap_or_default()
                        ));
                    }
                    if !new_leaks.is_empty() {
                        parts.push(format!("rendered DOM leaked {:?}", new_leaks));
                    }
                    findings.push(BrowserBoundaryFinding {
                        route: cap.route.clone(),
                        mutation_kind: mutation_kind.clone(),
                        console_errors: added_console_errors,
                        dom_leak_tokens: new_leaks,
                        explanation: format!(
                            "Frontend route `{}` failed under `{mutation_kind}` boundary payload: {}",
                            cap.route,
                            parts.join("; ")
                        ),
                    });
                }
            }
        }
        Ok(())
    }
    .await;

    supervisor.shutdown().await;
    run_res?;

    let passed = findings.is_empty();
    let summary = if passed {
        format!(
            "Probed {} frontend route(s) across {} boundary mutation pass(es): 0 JS crashes or NaN/undefined DOM leaks.",
            routes.len(),
            mutations_tested
        )
    } else {
        format!(
            "Frontend boundary probe caught {} UI defect(s): {}",
            findings.len(),
            findings[0].explanation
        )
    };

    Ok(BrowserBoundaryProbeReport {
        routes_probed: routes.len(),
        mutations_tested,
        findings,
        passed,
        summary,
    })
}
