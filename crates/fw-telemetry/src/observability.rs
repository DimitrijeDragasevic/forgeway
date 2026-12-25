//! Zero-hand-written-config Perses dashboard (`PersesDashboardSpec`) and SLO alert rule
//! (`SloAlertRule`) generator for Forgeway services (`product-plan.md §3.8, §3.10`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use fw_protocol::{sha256_hex, ForgewayConfig, GeneratedFile, RiskLevel};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::store::render_clickhouse_schema_sql;
use crate::TelemetryError;

fn default_window_limit() -> usize {
    500
}

/// Generated SLO alert rule threshold definition serialized into
/// `observability/alerts/<service>-slo.json` and evaluated by [`crate::AlarmEngine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SloAlertRule {
    pub rule_id: String,
    pub service: String,
    pub slo_target_availability: f64,
    pub max_error_rate: f64,
    pub max_p99_ms: f64,
    pub min_sample_count: u64,
    #[serde(default = "default_window_limit")]
    pub window_limit: usize,
    pub severity: RiskLevel,
}

/// Perses resource metadata block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersesMetadata {
    pub name: String,
    pub project: String,
    pub version: u64,
}

/// Perses display header block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersesDisplay {
    pub name: String,
    #[serde(default)]
    pub description: String,
}

/// Perses plugin block (`kind` + `spec`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersesPluginSpec {
    pub kind: String,
    pub spec: Value,
}

/// Perses datasource specification embedded in a generated dashboard.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersesDatasourceSpec {
    pub default: bool,
    pub plugin: PersesPluginSpec,
}

/// Perses query entry attached to a dashboard panel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersesQuerySpec {
    pub kind: String,
    pub spec: PersesPluginSpec,
}

/// Perses `Panel` definition within `PersesDashboardBody.panels`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersesPanel {
    pub kind: String,
    pub spec: PersesPanelBody,
}

/// Inner specification of a Perses `Panel`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersesPanelBody {
    pub display: PersesDisplay,
    pub plugin: PersesPluginSpec,
    pub queries: Vec<PersesQuerySpec>,
}

/// Grid placement entry inside a Perses `Grid` layout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersesGridItem {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub content: PersesJsonRef,
}

/// JSON pointer reference (`{"$ref": "#/spec/panels/..."}`) used by Perses layouts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersesJsonRef {
    #[serde(rename = "$ref")]
    pub json_ref: String,
}

/// Perses `Grid` layout specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersesGridLayout {
    pub kind: String,
    pub spec: PersesGridLayoutBody,
}

/// Inner body of a Perses `Grid` layout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersesGridLayoutBody {
    pub display: PersesDisplay,
    pub items: Vec<PersesGridItem>,
}

/// Inner `spec` of a [`PersesDashboardSpec`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersesDashboardBody {
    pub display: PersesDisplay,
    pub duration: String,
    pub datasources: BTreeMap<String, PersesDatasourceSpec>,
    pub panels: BTreeMap<String, PersesPanel>,
    pub layouts: Vec<PersesGridLayout>,
}

/// Complete Perses `Dashboard` CR/JSON document (`kind: "Dashboard"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersesDashboardSpec {
    pub kind: String,
    pub metadata: PersesMetadata,
    pub spec: PersesDashboardBody,
}

/// Bundle of generated Perses dashboards, SLO alert rules, ClickHouse DDL, and
/// deterministic [`GeneratedFile`] artifacts ready to commit into the customer repository.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeneratedObservabilityBundle {
    pub project_name: String,
    pub services: Vec<String>,
    pub dashboards: Vec<PersesDashboardSpec>,
    pub alert_rules: Vec<SloAlertRule>,
    pub clickhouse_schema_sql: String,
    pub files: Vec<GeneratedFile>,
}

/// Generates Perses `Dashboard` specifications (`observability/dashboards/<service>.perses.json`)
/// and SLO alert rule definitions (`observability/alerts/<service>-slo.json`) for every service
/// in `config.services` plus `discovered_services` (falling back to `config.project.name` when
/// no explicit services are listed).
pub fn generate_service_observability(
    config: &ForgewayConfig,
    discovered_services: &[String],
    slo_target_availability: f64,
    p99_budget_ms: f64,
) -> GeneratedObservabilityBundle {
    let mut service_set = BTreeSet::new();
    for svc in &config.services {
        let trimmed = svc.name.trim();
        if !trimmed.is_empty() {
            service_set.insert(trimmed.to_string());
        }
    }
    for svc in discovered_services {
        let trimmed = svc.trim();
        if !trimmed.is_empty() {
            service_set.insert(trimmed.to_string());
        }
    }
    if service_set.is_empty() {
        let fallback = config.project.name.trim();
        service_set.insert(if fallback.is_empty() {
            "service".to_string()
        } else {
            fallback.to_string()
        });
    }

    let normalized_availability = if !slo_target_availability.is_finite() {
        0.99
    } else if slo_target_availability > 1.0 {
        (slo_target_availability / 100.0).clamp(0.0, 1.0)
    } else {
        slo_target_availability.clamp(0.0, 1.0)
    };
    let max_error_rate = ((1.0 - normalized_availability) * 1_000_000.0).round() / 1_000_000.0;
    let effective_p99_ms = if p99_budget_ms.is_finite() && p99_budget_ms > 0.0 {
        p99_budget_ms
    } else {
        250.0
    };
    let severity = if normalized_availability >= 0.999 {
        RiskLevel::Critical
    } else {
        RiskLevel::High
    };

    let project_slug = sanitize_slug(&config.project.name);
    let services: Vec<String> = service_set.into_iter().collect();

    let mut dashboards = Vec::with_capacity(services.len());
    let mut alert_rules = Vec::with_capacity(services.len());
    let mut raw_files: Vec<(String, String)> = Vec::with_capacity(services.len() * 2);

    for service in &services {
        let svc_slug = sanitize_slug(service);
        let dashboard = build_perses_dashboard(
            &project_slug,
            service,
            &svc_slug,
            normalized_availability,
            effective_p99_ms,
        );
        let rule = SloAlertRule {
            rule_id: format!("{svc_slug}-slo-burn"),
            service: service.clone(),
            slo_target_availability: normalized_availability,
            max_error_rate,
            max_p99_ms: effective_p99_ms,
            min_sample_count: 5,
            window_limit: default_window_limit(),
            severity,
        };

        let dash_json =
            serde_json::to_string_pretty(&dashboard).unwrap_or_else(|_| "{}".to_string());
        let rule_json = serde_json::to_string_pretty(&rule).unwrap_or_else(|_| "{}".to_string());

        raw_files.push((
            format!("observability/dashboards/{svc_slug}.perses.json"),
            format!("{dash_json}\n"),
        ));
        raw_files.push((
            format!("observability/alerts/{svc_slug}-slo.json"),
            format!("{rule_json}\n"),
        ));

        dashboards.push(dashboard);
        alert_rules.push(rule);
    }

    raw_files.sort_by(|a, b| a.0.cmp(&b.0));
    let files = raw_files
        .into_iter()
        .map(|(relative_path, content)| {
            let sha256 = sha256_hex(content.as_bytes());
            GeneratedFile {
                relative_path,
                content,
                sha256,
            }
        })
        .collect();

    GeneratedObservabilityBundle {
        project_name: config.project.name.clone(),
        services,
        dashboards,
        alert_rules,
        clickhouse_schema_sql: render_clickhouse_schema_sql(),
        files,
    }
}

/// Writes every [`GeneratedFile`] in `bundle` to `output_dir` with symlink/traversal guards
/// and optional overwrite protection.
pub fn write_observability_bundle(
    bundle: &GeneratedObservabilityBundle,
    output_dir: &Path,
    overwrite: bool,
) -> Result<Vec<PathBuf>, TelemetryError> {
    if output_dir.as_os_str().is_empty() {
        return Err(TelemetryError::UnsafePath {
            path: String::new(),
            reason: "output_dir must not be empty".to_string(),
        });
    }

    for ancestor in output_dir.ancestors() {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        match fs::symlink_metadata(ancestor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(TelemetryError::UnsafePath {
                        path: ancestor.display().to_string(),
                        reason: "output_dir must not be a symlink".to_string(),
                    });
                }
                if !meta.is_dir() {
                    return Err(TelemetryError::UnsafePath {
                        path: ancestor.display().to_string(),
                        reason: "output_dir path is not a directory".to_string(),
                    });
                }
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(TelemetryError::Io(e)),
        }
    }

    let mut targets = Vec::with_capacity(bundle.files.len());
    for file in &bundle.files {
        let segs = validate_safe_relative_path(&file.relative_path)?;
        let mut cursor = output_dir.to_path_buf();
        for dir_seg in &segs[..segs.len() - 1] {
            cursor.push(dir_seg);
            if let Ok(meta) = fs::symlink_metadata(&cursor) {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(TelemetryError::UnsafePath {
                        path: cursor.display().to_string(),
                        reason: "intermediate target path is a symlink or non-directory"
                            .to_string(),
                    });
                }
            }
        }
        let dst = cursor.join(&segs[segs.len() - 1]);
        if let Ok(meta) = fs::symlink_metadata(&dst) {
            if meta.file_type().is_symlink() || meta.is_dir() {
                return Err(TelemetryError::UnsafePath {
                    path: dst.display().to_string(),
                    reason: "target file path is a symlink or directory".to_string(),
                });
            }
            if !overwrite {
                return Err(TelemetryError::FileAlreadyExists {
                    path: dst.display().to_string(),
                });
            }
        }
        targets.push((segs, dst, file.content.as_str()));
    }

    fs::create_dir_all(output_dir)?;
    let mut written = Vec::with_capacity(targets.len());
    for (segs, dst, content) in targets {
        let mut cursor = output_dir.to_path_buf();
        for dir_seg in &segs[..segs.len() - 1] {
            cursor.push(dir_seg);
            if !cursor.exists() {
                fs::create_dir(&cursor)?;
            }
        }
        fs::write(&dst, content.as_bytes())?;
        written.push(dst);
    }
    Ok(written)
}

fn build_perses_dashboard(
    project_slug: &str,
    service_name: &str,
    svc_slug: &str,
    availability_target: f64,
    p99_budget_ms: f64,
) -> PersesDashboardSpec {
    let mut datasources = BTreeMap::new();
    datasources.insert(
        "forgeway_telemetry".to_string(),
        PersesDatasourceSpec {
            default: true,
            plugin: PersesPluginSpec {
                kind: "ForgewayClickHouseDatasource".to_string(),
                spec: json!({
                    "gatewayQueryPath": format!("/api/v1/query?service={service_name}"),
                    "clickhouseDatabase": "default",
                    "tables": ["otel_spans", "otel_metrics", "otel_logs"],
                }),
            },
        },
    );

    let mut panels = BTreeMap::new();
    panels.insert(
        "request_rate".to_string(),
        make_panel(
            "Request Rate",
            format!("Inbound request span throughput (req/s) for `{service_name}`"),
            "TimeSeriesChart",
            json!({ "unit": { "kind": "Decimal" } }),
            format!(r#"sum(rate(http_requests_total{{service="{service_name}"}}[5m]))"#),
            format!(
                "SELECT toStartOfMinute(recorded_at_utc) AS ts, count() / 60.0 AS rps \
                 FROM otel_spans WHERE service_name = '{service_name}' GROUP BY ts ORDER BY ts"
            ),
            service_name,
        ),
    );
    panels.insert(
        "error_rate_pct".to_string(),
        make_panel(
            "Error Rate %",
            format!(
                "5xx / error span percentage vs {:.2}% SLO availability target",
                availability_target * 100.0
            ),
            "TimeSeriesChart",
            json!({
                "unit": { "kind": "Percent" },
                "thresholds": {
                    "steps": [
                        { "value": (1.0 - availability_target) * 100.0, "color": "red" }
                    ]
                }
            }),
            format!(
                r#"100 * sum(rate(http_request_errors_total{{service="{service_name}"}}[5m])) / clamp_min(sum(rate(http_requests_total{{service="{service_name}"}}[5m])), 1e-9)"#
            ),
            format!(
                "SELECT toStartOfMinute(recorded_at_utc) AS ts, \
                 100.0 * countIf(is_error = 1) / greatest(count(), 1) AS error_rate_pct \
                 FROM otel_spans WHERE service_name = '{service_name}' GROUP BY ts ORDER BY ts"
            ),
            service_name,
        ),
    );
    panels.insert(
        "latency_percentiles".to_string(),
        make_panel(
            "Latency p50/p95/p99",
            format!(
                "Span latency percentiles (ms) against {:.1}ms p99 budget",
                p99_budget_ms
            ),
            "TimeSeriesChart",
            json!({
                "unit": { "kind": "Milliseconds" },
                "thresholds": {
                    "steps": [
                        { "value": p99_budget_ms, "color": "orange" }
                    ]
                }
            }),
            format!(
                r#"histogram_quantile(0.99, sum by (le) (rate(http_request_duration_ms_bucket{{service="{service_name}"}}[5m])))"#
            ),
            format!(
                "SELECT toStartOfMinute(recorded_at_utc) AS ts, \
                 quantileExact(0.50)(duration_ms) AS p50_ms, \
                 quantileExact(0.95)(duration_ms) AS p95_ms, \
                 quantileExact(0.99)(duration_ms) AS p99_ms \
                 FROM otel_spans WHERE service_name = '{service_name}' GROUP BY ts ORDER BY ts"
            ),
            service_name,
        ),
    );
    panels.insert(
        "db_and_outbound_spans".to_string(),
        make_panel(
            "DB/Outbound Spans",
            format!("Database queries and outbound dependency spans for `{service_name}`"),
            "TimeSeriesChart",
            json!({ "unit": { "kind": "Milliseconds" } }),
            format!(
                r#"topk(10, sum by (route) (rate(http_requests_total{{service="{service_name}"}}[5m])))"#
            ),
            format!(
                "SELECT operation_name, count() AS calls, quantileExact(0.95)(duration_ms) AS p95_ms \
                 FROM otel_spans WHERE service_name = '{service_name}' \
                 GROUP BY operation_name ORDER BY calls DESC LIMIT 20"
            ),
            service_name,
        ),
    );
    panels.insert(
        "active_alarms".to_string(),
        make_panel(
            "Active Alarms",
            format!("Firing and acknowledged Forgeway SLO alarms for `{service_name}`"),
            "StatChart",
            json!({ "calculation": "last-number" }),
            format!(r#"sum(http_request_errors_total{{service="{service_name}"}})"#),
            format!(
                "SELECT count() AS active_alarms FROM alarms \
                 WHERE service = '{service_name}' AND state IN ('firing', 'acknowledged')"
            ),
            service_name,
        ),
    );

    let layouts = vec![PersesGridLayout {
        kind: "Grid".to_string(),
        spec: PersesGridLayoutBody {
            display: PersesDisplay {
                name: format!("{service_name} Golden Signals & SLOs"),
                description:
                    "Generated automatically by Forgeway from forgeway.toml and OTel store"
                        .to_string(),
            },
            items: vec![
                PersesGridItem {
                    x: 0,
                    y: 0,
                    width: 8,
                    height: 8,
                    content: PersesJsonRef {
                        json_ref: "#/spec/panels/request_rate".to_string(),
                    },
                },
                PersesGridItem {
                    x: 8,
                    y: 0,
                    width: 8,
                    height: 8,
                    content: PersesJsonRef {
                        json_ref: "#/spec/panels/error_rate_pct".to_string(),
                    },
                },
                PersesGridItem {
                    x: 16,
                    y: 0,
                    width: 8,
                    height: 8,
                    content: PersesJsonRef {
                        json_ref: "#/spec/panels/latency_percentiles".to_string(),
                    },
                },
                PersesGridItem {
                    x: 0,
                    y: 8,
                    width: 16,
                    height: 8,
                    content: PersesJsonRef {
                        json_ref: "#/spec/panels/db_and_outbound_spans".to_string(),
                    },
                },
                PersesGridItem {
                    x: 16,
                    y: 8,
                    width: 8,
                    height: 8,
                    content: PersesJsonRef {
                        json_ref: "#/spec/panels/active_alarms".to_string(),
                    },
                },
            ],
        },
    }];

    PersesDashboardSpec {
        kind: "Dashboard".to_string(),
        metadata: PersesMetadata {
            name: format!("{svc_slug}-overview"),
            project: project_slug.to_string(),
            version: 1,
        },
        spec: PersesDashboardBody {
            display: PersesDisplay {
                name: format!("{service_name} Service Overview"),
                description: format!(
                    "Zero-config Perses observability dashboard for {service_name}"
                ),
            },
            duration: "1h".to_string(),
            datasources,
            panels,
            layouts,
        },
    }
}

fn make_panel(
    name: &str,
    description: String,
    chart_kind: &str,
    chart_spec: Value,
    promql_query: String,
    sql_query: String,
    service_name: &str,
) -> PersesPanel {
    PersesPanel {
        kind: "Panel".to_string(),
        spec: PersesPanelBody {
            display: PersesDisplay {
                name: name.to_string(),
                description,
            },
            plugin: PersesPluginSpec {
                kind: chart_kind.to_string(),
                spec: chart_spec,
            },
            queries: vec![PersesQuerySpec {
                kind: "TimeSeriesQuery".to_string(),
                spec: PersesPluginSpec {
                    kind: "ForgewayTelemetryQuery".to_string(),
                    spec: json!({
                        "datasource": "forgeway_telemetry",
                        "service": service_name,
                        "query": promql_query,
                        "sql": sql_query,
                    }),
                },
            }],
        },
    }
}

fn sanitize_slug(raw: &str) -> String {
    let mut slug = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if (ch == '-' || ch == '_' || ch == '.' || ch.is_whitespace())
            && !slug.is_empty()
            && !prev_dash
        {
            slug.push('-');
            prev_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "service".to_string()
    } else {
        slug
    }
}

pub(crate) fn validate_safe_relative_path(rel: &str) -> Result<Vec<String>, TelemetryError> {
    if rel.is_empty() || rel.ends_with('/') || rel.contains('\\') || rel.contains('\0') {
        return Err(TelemetryError::UnsafePath {
            path: rel.to_string(),
            reason: "relative_path must be a clean POSIX relative file path".to_string(),
        });
    }
    let path = Path::new(rel);
    if path.is_absolute() {
        return Err(TelemetryError::UnsafePath {
            path: rel.to_string(),
            reason: "absolute path is forbidden".to_string(),
        });
    }
    let mut segments = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Normal(os) => {
                let Some(seg) = os.to_str() else {
                    return Err(TelemetryError::UnsafePath {
                        path: rel.to_string(),
                        reason: "non-UTF-8 segment".to_string(),
                    });
                };
                if seg.is_empty() || seg == "." || seg == ".." {
                    return Err(TelemetryError::UnsafePath {
                        path: rel.to_string(),
                        reason: "dot or parent segment is forbidden".to_string(),
                    });
                }
                segments.push(seg.to_string());
            }
            _ => {
                return Err(TelemetryError::UnsafePath {
                    path: rel.to_string(),
                    reason: "non-normal path component is forbidden".to_string(),
                });
            }
        }
    }
    if segments.is_empty() {
        return Err(TelemetryError::UnsafePath {
            path: rel.to_string(),
            reason: "empty relative path".to_string(),
        });
    }
    Ok(segments)
}
