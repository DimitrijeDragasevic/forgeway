//! OpenTofu & Terraform `plan.json` blast-radius and monthly SKU cost scorer.
//!
//! Operates strictly on serialized `tofu show -json` / `terraform show -json`
//! payloads with zero binary execution (100% BUSL-safe).

use mf_protocol::{IacBlastRadiusReport, ResourceActionCounts, RiskLevel};
use serde::Deserialize;
use serde_json::Value;

use crate::GateError;

/// Stateful database and object/volume storage resource types whose deletion or
/// replacement poses critical data-loss risk.
pub const STATEFUL_RESOURCE_TYPES: &[&str] = &[
    "aws_db_instance",
    "aws_rds_cluster",
    "aws_s3_bucket",
    "aws_dynamodb_table",
    "google_sql_database_instance",
    "google_storage_bucket",
    "kubernetes_persistent_volume_claim",
];

#[derive(Debug, Deserialize)]
struct RawPlan {
    #[serde(default)]
    #[allow(dead_code)]
    format_version: Option<String>,
    #[serde(default)]
    terraform_version: Option<String>,
    #[serde(default)]
    resource_changes: Option<Vec<RawResourceChange>>,
}

#[derive(Debug, Deserialize)]
struct RawResourceChange {
    #[serde(default)]
    address: Option<String>,
    #[serde(rename = "type", default)]
    resource_type: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    change: Option<RawChangeDetail>,
}

#[derive(Debug, Deserialize)]
struct RawChangeDetail {
    #[serde(default)]
    actions: Vec<String>,
    #[serde(default)]
    before: Option<Value>,
    #[serde(default)]
    after: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClassifiedAction {
    Create,
    Update,
    Replace,
    Delete,
    NoOp,
}

impl ClassifiedAction {
    fn as_label(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Update => "update",
            Self::Replace => "replace",
            Self::Delete => "delete",
            Self::NoOp => "no-op",
        }
    }
}

/// Returns `true` if `resource_type` is a stateful database or storage resource.
pub fn is_stateful_resource_type(resource_type: &str) -> bool {
    STATEFUL_RESOURCE_TYPES.contains(&resource_type)
}

/// Returns `true` if `resource_type` governs cloud IAM permissions or network security boundaries.
pub fn is_iam_or_network_resource_type(resource_type: &str) -> bool {
    resource_type.starts_with("aws_iam_")
        || resource_type.starts_with("aws_security_group")
        || resource_type.starts_with("aws_vpc_security_group_")
        || resource_type.starts_with("aws_network_acl")
        || resource_type.starts_with("google_project_iam_")
        || resource_type.starts_with("google_compute_firewall")
        || resource_type.starts_with("kubernetes_cluster_role")
        || resource_type.starts_with("kubernetes_network_policy")
}

/// Scores a `terraform show -json` / `tofu show -json` plan document for
/// blast radius, IAM/network sensitivity, and estimated monthly USD delta.
pub fn score_plan_json(
    raw_json: &str,
    engine_hint: Option<&str>,
) -> Result<IacBlastRadiusReport, GateError> {
    let trimmed = raw_json.trim();
    if trimmed.is_empty() {
        return Err(GateError::InvalidPlanJson(
            "plan JSON payload must not be empty".to_string(),
        ));
    }

    let root_value: Value =
        serde_json::from_str(trimmed).map_err(|e| GateError::InvalidPlanJson(e.to_string()))?;
    if !root_value.is_object() {
        return Err(GateError::InvalidPlanJson(
            "plan JSON root must be an object".to_string(),
        ));
    }

    let plan: RawPlan = serde_json::from_value(root_value)
        .map_err(|e| GateError::InvalidPlanJson(e.to_string()))?;

    let engine = detect_engine(plan.terraform_version.as_deref(), engine_hint);

    let mut counts = ResourceActionCounts::default();
    let mut destructive_resources = Vec::new();
    let mut iam_or_network_changes = Vec::new();
    let mut monthly_delta_usd = 0.0_f64;
    let mut stateful_destroyed_or_replaced = false;
    let mut unguarded_stateful_destruction = false;

    for rc in plan.resource_changes.unwrap_or_default() {
        let Some(change) = rc.change else {
            counts.no_op += 1;
            continue;
        };

        let classified = classify_actions(&change.actions);
        let address = rc
            .address
            .filter(|a| !a.trim().is_empty())
            .unwrap_or_else(|| {
                if rc.name.is_empty() {
                    rc.resource_type.clone()
                } else {
                    format!("{}.{}", rc.resource_type, rc.name)
                }
            });

        match classified {
            ClassifiedAction::Create => {
                counts.create += 1;
                monthly_delta_usd +=
                    estimate_resource_monthly_usd(&rc.resource_type, change.after.as_ref());
            }
            ClassifiedAction::Update => {
                counts.update += 1;
                let before_cost =
                    estimate_resource_monthly_usd(&rc.resource_type, change.before.as_ref());
                let after_cost =
                    estimate_resource_monthly_usd(&rc.resource_type, change.after.as_ref());
                monthly_delta_usd += after_cost - before_cost;
            }
            ClassifiedAction::Replace => {
                counts.replace += 1;
                let before_cost =
                    estimate_resource_monthly_usd(&rc.resource_type, change.before.as_ref());
                let after_cost =
                    estimate_resource_monthly_usd(&rc.resource_type, change.after.as_ref());
                monthly_delta_usd += after_cost - before_cost;
            }
            ClassifiedAction::Delete => {
                counts.delete += 1;
                monthly_delta_usd -=
                    estimate_resource_monthly_usd(&rc.resource_type, change.before.as_ref());
            }
            ClassifiedAction::NoOp => {
                counts.no_op += 1;
            }
        }

        let is_stateful = is_stateful_resource_type(&rc.resource_type);

        if matches!(
            classified,
            ClassifiedAction::Delete | ClassifiedAction::Replace
        ) {
            if is_stateful {
                stateful_destroyed_or_replaced = true;
                if !has_deletion_protection(change.after.as_ref()) {
                    unguarded_stateful_destruction = true;
                }
                destructive_resources.push(format!(
                    "{} [stateful:{}]",
                    address,
                    classified.as_label()
                ));
            } else {
                destructive_resources.push(format!("{} [{}]", address, classified.as_label()));
            }
        }

        if classified != ClassifiedAction::NoOp
            && is_iam_or_network_resource_type(&rc.resource_type)
        {
            iam_or_network_changes.push(address);
        }
    }

    let estimated_monthly_delta_usd = round_cents(monthly_delta_usd);

    let risk_floor = if stateful_destroyed_or_replaced {
        RiskLevel::Critical
    } else if !destructive_resources.is_empty() || !iam_or_network_changes.is_empty() {
        RiskLevel::High
    } else if counts.update > 0 || estimated_monthly_delta_usd > 100.0 {
        RiskLevel::Medium
    } else {
        RiskLevel::Low
    };

    let passed_policy = risk_floor != RiskLevel::Critical && !unguarded_stateful_destruction;

    Ok(IacBlastRadiusReport {
        engine,
        actions: counts,
        destructive_resources,
        iam_or_network_changes,
        estimated_monthly_delta_usd,
        risk_floor,
        passed_policy,
    })
}

fn detect_engine(terraform_version: Option<&str>, engine_hint: Option<&str>) -> String {
    let hint_opentofu = engine_hint.is_some_and(|h| {
        let h = h.trim();
        h.eq_ignore_ascii_case("opentofu") || h.eq_ignore_ascii_case("tofu")
    });
    let version_opentofu =
        terraform_version.is_some_and(|v| v.to_ascii_lowercase().contains("opentofu"));

    if hint_opentofu || version_opentofu {
        "opentofu".to_string()
    } else {
        "terraform".to_string()
    }
}

fn classify_actions(actions: &[String]) -> ClassifiedAction {
    match actions {
        [only] if only == "create" => ClassifiedAction::Create,
        [only] if only == "update" => ClassifiedAction::Update,
        [only] if only == "delete" => ClassifiedAction::Delete,
        [only] if only == "no-op" || only == "read" => ClassifiedAction::NoOp,
        [first, second]
            if (first == "delete" && second == "create")
                || (first == "create" && second == "delete") =>
        {
            ClassifiedAction::Replace
        }
        other => {
            let has_create = other.iter().any(|a| a == "create");
            let has_delete = other.iter().any(|a| a == "delete");
            let has_update = other.iter().any(|a| a == "update");
            if has_create && has_delete {
                ClassifiedAction::Replace
            } else if has_delete {
                ClassifiedAction::Delete
            } else if has_create {
                ClassifiedAction::Create
            } else if has_update {
                ClassifiedAction::Update
            } else {
                ClassifiedAction::NoOp
            }
        }
    }
}

fn has_deletion_protection(after: Option<&Value>) -> bool {
    let Some(obj) = after.and_then(Value::as_object) else {
        return false;
    };
    let dp = obj
        .get("deletion_protection")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let dp_gcp = obj
        .get("deletion_protection_enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let prevent = obj
        .get("prevent_destroy")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    dp || dp_gcp || prevent
}

fn round_cents(val: f64) -> f64 {
    let rounded = (val * 100.0).round() / 100.0;
    if rounded.abs() < 0.005 {
        0.0
    } else {
        rounded
    }
}

/// Deterministic monthly USD estimator from resource type and attribute map.
fn estimate_resource_monthly_usd(resource_type: &str, state: Option<&Value>) -> f64 {
    let Some(obj) = state.and_then(Value::as_object) else {
        // Fixed-rate resources may still have minimal objects, handled only when object is present;
        // on delete `before` is the state object, on create `after` is the state object.
        return 0.0;
    };

    let mut total = 0.0_f64;

    // 1. Fixed baseline infrastructure services (NAT Gateway & LoadBalancers).
    match resource_type {
        "aws_nat_gateway" | "google_compute_router_nat" => {
            total += 32.85;
        }
        "aws_lb" | "aws_alb" | "aws_elb" | "google_compute_forwarding_rule" => {
            total += 22.50;
        }
        "kubernetes_service" | "kubernetes_service_v1" if is_k8s_load_balancer(obj) => {
            total += 22.50;
        }
        _ => {}
    }

    // 2. RDS / Managed Database instance classes (`instance_class` / `db_instance_class`).
    let is_rds_resource = resource_type.starts_with("aws_db_")
        || resource_type.starts_with("aws_rds_")
        || resource_type.starts_with("aws_docdb_")
        || resource_type.starts_with("aws_neptune_");

    if let Some(rds_class) = obj
        .get("instance_class")
        .or_else(|| obj.get("db_instance_class"))
        .and_then(Value::as_str)
    {
        let mut db_cost = score_aws_db_class(rds_class);
        if obj
            .get("multi_az")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            db_cost *= 2.0;
        }
        total += db_cost;
    } else if let Some(inst_type) = obj.get("instance_type").and_then(Value::as_str) {
        if is_rds_resource || inst_type.starts_with("db.") {
            let mut db_cost = score_aws_db_class(inst_type);
            if obj
                .get("multi_az")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                db_cost *= 2.0;
            }
            total += db_cost;
        } else {
            let replicas = obj
                .get("desired_capacity")
                .or_else(|| obj.get("instance_count"))
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .max(1) as f64;
            total += score_aws_instance_type(inst_type) * replicas;
        }
    }

    // 3. GCP Compute & Cloud SQL (`machine_type` / `settings.tier`).
    if let Some(machine_type) = obj.get("machine_type").and_then(Value::as_str) {
        let nodes = obj
            .get("node_count")
            .or_else(|| obj.get("initial_node_count"))
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .max(1) as f64;
        total += score_gcp_machine_type(machine_type) * nodes;
    }
    if let Some(tier) = extract_gcp_sql_tier(obj) {
        total += score_gcp_sql_tier(tier);
    }

    // 4. Provisioned block/database storage (`allocated_storage`, `disk_size_gb`, `size`).
    if let Some(gb) = extract_f64(obj.get("allocated_storage")) {
        let storage_rate = match obj.get("storage_type").and_then(Value::as_str) {
            Some("io1" | "io2") => 0.125,
            Some("gp3") => 0.08,
            _ => 0.115,
        };
        total += gb.max(0.0) * storage_rate;
    }

    if let Some(gb) = extract_gcp_disk_gb(obj) {
        let rate = if resource_type == "google_sql_database_instance" {
            0.17
        } else {
            0.10
        };
        total += gb.max(0.0) * rate;
    } else if matches!(
        resource_type,
        "aws_ebs_volume" | "google_compute_disk" | "kubernetes_persistent_volume_claim"
    ) {
        if let Some(gb) = extract_f64(obj.get("size")) {
            total += gb.max(0.0) * 0.10;
        }
    }

    total
}

fn is_k8s_load_balancer(obj: &serde_json::Map<String, Value>) -> bool {
    if obj
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| t.eq_ignore_ascii_case("LoadBalancer"))
    {
        return true;
    }
    match obj.get("spec") {
        Some(Value::Object(spec)) => spec
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|t| t.eq_ignore_ascii_case("LoadBalancer")),
        Some(Value::Array(specs)) => specs.iter().any(|s| {
            s.as_object()
                .and_then(|m| m.get("type"))
                .and_then(Value::as_str)
                .is_some_and(|t| t.eq_ignore_ascii_case("LoadBalancer"))
        }),
        _ => false,
    }
}

fn extract_gcp_sql_tier(obj: &serde_json::Map<String, Value>) -> Option<&str> {
    if let Some(t) = obj.get("tier").and_then(Value::as_str) {
        return Some(t);
    }
    match obj.get("settings") {
        Some(Value::Object(s)) => s.get("tier").and_then(Value::as_str),
        Some(Value::Array(arr)) => arr
            .first()
            .and_then(Value::as_object)
            .and_then(|s| s.get("tier"))
            .and_then(Value::as_str),
        _ => None,
    }
}

fn extract_gcp_disk_gb(obj: &serde_json::Map<String, Value>) -> Option<f64> {
    if let Some(gb) = extract_f64(obj.get("disk_size_gb").or_else(|| obj.get("disk_size"))) {
        return Some(gb);
    }
    match obj.get("settings") {
        Some(Value::Object(s)) => extract_f64(s.get("disk_size")),
        Some(Value::Array(arr)) => arr
            .first()
            .and_then(Value::as_object)
            .and_then(|s| extract_f64(s.get("disk_size"))),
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

fn score_aws_db_class(class: &str) -> f64 {
    let stripped = class
        .trim()
        .strip_prefix("db.")
        .unwrap_or_else(|| class.trim());
    score_aws_instance_type(stripped) * 1.45
}

fn score_aws_instance_type(instance_type: &str) -> f64 {
    let lower = instance_type.trim().to_ascii_lowercase();
    let Some((family, size)) = lower.split_once('.') else {
        return 70.0;
    };

    let base_large_usd = if family.starts_with('t') {
        60.0
    } else if family.starts_with('c') {
        62.0
    } else if family.starts_with('r') || family.starts_with('x') {
        92.0
    } else if family.starts_with('i') || family.starts_with('d') {
        115.0
    } else if family.starts_with('g') {
        380.0
    } else if family.starts_with('p') {
        1200.0
    } else {
        70.0
    };

    let multiplier = match size {
        "nano" => 0.0625,
        "micro" => 0.125,
        "small" => 0.25,
        "medium" => 0.5,
        "large" => 1.0,
        "xlarge" => 2.0,
        "metal" => 48.0,
        s if s.ends_with("xlarge") => s
            .trim_end_matches("xlarge")
            .parse::<f64>()
            .map(|n| n * 2.0)
            .unwrap_or(2.0),
        _ => 1.0,
    };

    base_large_usd * multiplier
}

fn score_gcp_machine_type(machine_type: &str) -> f64 {
    let lower = machine_type.trim().to_ascii_lowercase();
    let short = lower.rsplit('/').next().unwrap_or(&lower);
    match short {
        "f1-micro" | "e2-micro" => 6.11,
        "g1-small" | "e2-small" => 12.23,
        "e2-medium" => 24.46,
        _ => {
            let parts: Vec<&str> = short.split('-').collect();
            if parts.len() >= 3 {
                if let Ok(vcpus) = parts[parts.len() - 1].parse::<f64>() {
                    let profile = parts[1];
                    let per_vcpu = match profile {
                        "highmem" => 33.0,
                        "highcpu" => 18.5,
                        _ if parts[0] == "e2" => 21.0,
                        _ => 24.5,
                    };
                    return vcpus * per_vcpu;
                }
            }
            49.0
        }
    }
}

fn score_gcp_sql_tier(tier: &str) -> f64 {
    let lower = tier.trim().to_ascii_lowercase();
    match lower.as_str() {
        "db-f1-micro" => 9.37,
        "db-g1-small" => 27.25,
        _ if lower.starts_with("db-custom-") => {
            let parts: Vec<&str> = lower.split('-').collect();
            if parts.len() >= 4 {
                let vcpus = parts[2].parse::<f64>().unwrap_or(2.0);
                let mem_mb = parts[3].parse::<f64>().unwrap_or(7680.0);
                return vcpus * 30.15 + (mem_mb / 1024.0) * 5.11;
            }
            98.0
        }
        _ => {
            let stripped = lower.strip_prefix("db-").unwrap_or(&lower);
            score_gcp_machine_type(stripped) * 1.45
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_opentofu_and_rds_replacement_critical_risk() {
        let plan = r#"{
            "format_version": "1.2",
            "terraform_version": "1.7.2 (OpenTofu)",
            "resource_changes": [
                {
                    "address": "aws_db_instance.primary",
                    "type": "aws_db_instance",
                    "name": "primary",
                    "change": {
                        "actions": ["delete", "create"],
                        "before": {
                            "instance_class": "db.r6g.large",
                            "allocated_storage": 100,
                            "storage_type": "gp3"
                        },
                        "after": {
                            "instance_class": "db.r6g.xlarge",
                            "allocated_storage": 200,
                            "storage_type": "gp3"
                        }
                    }
                },
                {
                    "address": "aws_s3_bucket.audit",
                    "type": "aws_s3_bucket",
                    "name": "audit",
                    "change": {
                        "actions": ["no-op"],
                        "before": {},
                        "after": {}
                    }
                }
            ]
        }"#;

        let report = score_plan_json(plan, None).expect("valid plan");
        assert_eq!(report.engine, "opentofu");
        assert_eq!(report.actions.replace, 1);
        assert_eq!(report.actions.no_op, 1);
        assert_eq!(report.risk_floor, RiskLevel::Critical);
        assert!(!report.passed_policy);
        assert_eq!(report.destructive_resources.len(), 1);
        assert!(report.destructive_resources[0].contains("aws_db_instance.primary"));
        assert!(report.destructive_resources[0].contains("stateful"));
        assert!(report.estimated_monthly_delta_usd > 100.0);
    }

    #[test]
    fn engine_hint_overrides_to_opentofu_and_scores_iam_and_sku_deltas() {
        let plan = r#"{
            "format_version": "1.2",
            "terraform_version": "1.8.0",
            "resource_changes": [
                {
                    "address": "aws_iam_role_policy.deploy",
                    "type": "aws_iam_role_policy",
                    "change": {
                        "actions": ["update"],
                        "before": {},
                        "after": {}
                    }
                },
                {
                    "address": "aws_nat_gateway.egress",
                    "type": "aws_nat_gateway",
                    "change": {
                        "actions": ["create"],
                        "before": null,
                        "after": {}
                    }
                },
                {
                    "address": "aws_lb.public",
                    "type": "aws_lb",
                    "change": {
                        "actions": ["create"],
                        "before": null,
                        "after": {}
                    }
                },
                {
                    "address": "aws_instance.worker",
                    "type": "aws_instance",
                    "change": {
                        "actions": ["update"],
                        "before": { "instance_type": "m5.large" },
                        "after": { "instance_type": "m5.2xlarge" }
                    }
                }
            ]
        }"#;

        let report = score_plan_json(plan, Some("opentofu")).expect("valid plan");
        assert_eq!(report.engine, "opentofu");
        assert_eq!(report.actions.create, 2);
        assert_eq!(report.actions.update, 2);
        assert_eq!(
            report.iam_or_network_changes,
            vec!["aws_iam_role_policy.deploy"]
        );
        assert_eq!(report.risk_floor, RiskLevel::High);
        assert!(report.passed_policy);
        // NAT ($32.85) + ALB ($22.50) + (m5.2xlarge $280 - m5.large $70 = $210) = $265.35
        assert!((report.estimated_monthly_delta_usd - 265.35).abs() < 0.01);
    }

    #[test]
    fn monthly_delta_over_100_raises_low_create_plan_to_medium() {
        let plan = r#"{
            "terraform_version": "1.9.1",
            "resource_changes": [
                {
                    "address": "google_compute_instance.analytics",
                    "type": "google_compute_instance",
                    "change": {
                        "actions": ["create"],
                        "before": null,
                        "after": {
                            "machine_type": "n2-standard-8",
                            "disk_size_gb": 200
                        }
                    }
                }
            ]
        }"#;

        let report = score_plan_json(plan, None).expect("valid plan");
        assert_eq!(report.engine, "terraform");
        assert_eq!(report.actions.create, 1);
        assert!(report.estimated_monthly_delta_usd > 100.0);
        assert_eq!(report.risk_floor, RiskLevel::Medium);
        assert!(report.passed_policy);
    }

    #[test]
    fn detects_rds_deletion_and_k8s_loadbalancer_cost_delta() {
        let plan = r#"{
            "format_version": "1.2",
            "terraform_version": "1.8.5",
            "resource_changes": [
                {
                    "address": "aws_rds_cluster.ledger",
                    "type": "aws_rds_cluster",
                    "change": {
                        "actions": ["delete"],
                        "before": {
                            "db_instance_class": "db.r6g.large",
                            "allocated_storage": 100
                        },
                        "after": null
                    }
                },
                {
                    "address": "kubernetes_service.gateway",
                    "type": "kubernetes_service",
                    "change": {
                        "actions": ["create"],
                        "before": null,
                        "after": {
                            "spec": [{ "type": "LoadBalancer" }]
                        }
                    }
                }
            ]
        }"#;

        let report = score_plan_json(plan, None).expect("valid plan");
        assert_eq!(report.engine, "terraform");
        assert_eq!(report.actions.delete, 1);
        assert_eq!(report.actions.create, 1);
        assert_eq!(report.risk_floor, RiskLevel::Critical);
        assert!(!report.passed_policy);
        assert!(report.destructive_resources[0].contains("aws_rds_cluster.ledger"));
        assert!(report.destructive_resources[0].contains("stateful:delete"));
        assert!(report.estimated_monthly_delta_usd < -100.0);
    }

    #[test]
    fn rejects_malformed_plan_json() {
        assert!(score_plan_json("", None).is_err());
        assert!(score_plan_json("[]", None).is_err());
        assert!(score_plan_json("{not-json", None).is_err());
    }
}
