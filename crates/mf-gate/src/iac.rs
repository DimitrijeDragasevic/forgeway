//! OpenTofu & Terraform `plan.json` blast-radius and monthly SKU cost scorer.
//!
//! Operates strictly on serialized `tofu show -json` / `terraform show -json`
//! payloads with zero binary execution (100% BUSL-safe).

use mf_protocol::{IacBlastRadiusReport, ResourceActionCounts, RiskLevel};
use serde::Deserialize;
use serde_json::Value;

use crate::GateError;

/// Stateful database, secret/KMS, and object/volume storage resource types whose deletion or
/// replacement poses critical data-loss risk.
pub const STATEFUL_RESOURCE_TYPES: &[&str] = &[
    "aws_db_instance",
    "aws_rds_cluster",
    "aws_s3_bucket",
    "aws_dynamodb_table",
    "aws_ebs_volume",
    "aws_efs_file_system",
    "aws_redshift_cluster",
    "aws_elasticache_cluster",
    "aws_elasticache_replication_group",
    "aws_secretsmanager_secret",
    "aws_kms_key",
    "aws_kms_replica_key",
    "aws_ecr_repository",
    "aws_cloudfront_distribution",
    "aws_route53_zone",
    "google_sql_database_instance",
    "google_storage_bucket",
    "google_spanner_instance",
    "google_spanner_database",
    "azurerm_storage_account",
    "azurerm_mssql_server",
    "azurerm_mssql_database",
    "azurerm_postgresql_flexible_server",
    "azurerm_cosmosdb_account",
    "azurerm_managed_disk",
    "azurerm_key_vault",
    "azurerm_key_vault_key",
    "azurerm_key_vault_secret",
    "kubernetes_persistent_volume_claim",
    "kubernetes_persistent_volume_claim_v1",
    "kubernetes_stateful_set",
    "kubernetes_stateful_set_v1",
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
    Unknown,
}

impl ClassifiedAction {
    fn as_label(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Update => "update",
            Self::Replace => "replace",
            Self::Delete => "delete",
            Self::NoOp => "no-op",
            Self::Unknown => "unknown",
        }
    }
}

/// Returns `true` if `resource_type` is a stateful database, key/secret, or storage resource.
pub fn is_stateful_resource_type(resource_type: &str) -> bool {
    STATEFUL_RESOURCE_TYPES.contains(&resource_type)
        || resource_type.starts_with("aws_elasticache_")
        || resource_type.starts_with("aws_kms_key")
        || resource_type.starts_with("google_spanner_")
        || resource_type.starts_with("azurerm_key_vault")
        || resource_type.starts_with("kubernetes_persistent_volume_claim")
        || resource_type.starts_with("kubernetes_stateful_set")
}

/// Returns `true` if `resource_type` governs cloud IAM permissions or network security boundaries.
pub fn is_iam_or_network_resource_type(resource_type: &str) -> bool {
    resource_type.starts_with("aws_iam_")
        || resource_type.starts_with("aws_s3_bucket_policy")
        || resource_type == "aws_s3_bucket_public_access_block"
        || resource_type == "aws_lambda_permission"
        || resource_type == "aws_lambda_function_url"
        || resource_type == "aws_cloudfront_distribution"
        || resource_type == "aws_cloudfront_origin_access_control"
        || resource_type == "aws_ecr_repository_policy"
        || resource_type == "aws_acm_certificate"
        || resource_type.starts_with("aws_kms_key")
        || resource_type.starts_with("aws_eks_access_")
        || resource_type.starts_with("aws_security_group")
        || resource_type.starts_with("aws_vpc_security_group_")
        || resource_type.starts_with("aws_network_acl")
        || resource_type.starts_with("google_project_iam_")
        || resource_type.starts_with("google_organization_iam_")
        || resource_type.starts_with("google_folder_iam_")
        || resource_type.starts_with("google_compute_firewall")
        || resource_type.starts_with("azurerm_role_assignment")
        || resource_type.starts_with("azurerm_role_definition")
        || resource_type.starts_with("azurerm_network_security_group")
        || resource_type.starts_with("azurerm_network_security_rule")
        || resource_type.starts_with("azurerm_subnet_network_security_group_association")
        || resource_type.starts_with("azurerm_federated_identity_credential")
        || resource_type.starts_with("azurerm_user_assigned_identity")
        || resource_type.starts_with("azurerm_key_vault")
        || resource_type.starts_with("azuread_")
        || resource_type.starts_with("kubernetes_role")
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
    let mut has_unknown_or_forget_action = false;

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
            ClassifiedAction::Unknown => {
                has_unknown_or_forget_action = true;
            }
        }

        let is_stateful = is_stateful_resource_type(&rc.resource_type);

        if matches!(
            classified,
            ClassifiedAction::Delete | ClassifiedAction::Replace
        ) {
            if is_stateful {
                stateful_destroyed_or_replaced = true;
                let protected = match classified {
                    ClassifiedAction::Delete => has_deletion_protection(change.before.as_ref()),
                    ClassifiedAction::Replace => {
                        has_deletion_protection(change.before.as_ref())
                            || has_deletion_protection(change.after.as_ref())
                    }
                    _ => false,
                };
                if !protected {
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
        } else if classified == ClassifiedAction::Unknown {
            let action_label = if change.actions.iter().any(|a| a == "forget") {
                "forget"
            } else {
                classified.as_label()
            };
            if is_stateful {
                destructive_resources.push(format!("{address} [stateful:{action_label}]"));
            } else {
                destructive_resources.push(format!("{address} [{action_label}]"));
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
    } else if !destructive_resources.is_empty()
        || !iam_or_network_changes.is_empty()
        || has_unknown_or_forget_action
    {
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
        [] => ClassifiedAction::NoOp,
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
            let has_unknown_or_forget = other.iter().any(|a| {
                !matches!(
                    a.as_str(),
                    "create" | "update" | "delete" | "no-op" | "read"
                )
            });
            if has_create && has_delete {
                ClassifiedAction::Replace
            } else if has_delete {
                ClassifiedAction::Delete
            } else if has_unknown_or_forget {
                ClassifiedAction::Unknown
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

fn has_deletion_protection(state: Option<&Value>) -> bool {
    let Some(obj) = state.and_then(Value::as_object) else {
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
    if !val.is_finite() {
        return 0.0;
    }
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

    // 1. Fixed baseline infrastructure services (NAT Gateway, LoadBalancers, EKS, Serverless, EIP).
    match resource_type {
        "aws_nat_gateway" | "google_compute_router_nat" | "azurerm_nat_gateway" => {
            total += 32.85;
        }
        "aws_lb" | "aws_alb" | "aws_elb" | "google_compute_forwarding_rule" | "azurerm_lb" => {
            total += 22.50;
        }
        "aws_eks_cluster" => {
            total += 73.00;
        }
        "aws_eks_node_group" => {
            total += estimate_aws_eks_node_group_monthly_usd(obj);
        }
        "aws_ecs_service" => {
            total += estimate_aws_ecs_service_monthly_usd(obj);
        }
        "aws_lambda_function" => {
            let mem_mb = extract_f64(obj.get("memory_size")).unwrap_or(512.0);
            total += if mem_mb <= 512.0 {
                1.50
            } else {
                (mem_mb / 512.0) * 1.50
            };
        }
        "aws_cloudfront_distribution" => {
            total += 0.50;
        }
        "aws_eip" => {
            total += 3.65;
        }
        "kubernetes_service" | "kubernetes_service_v1" if is_k8s_load_balancer(obj) => {
            total += 22.50;
        }
        _ => {}
    }

    // 1b. Azure Compute VMs, VMSS, AKS clusters, Azure SQL, and PostgreSQL Flexible Server.
    if resource_type.starts_with("azurerm_") {
        total += estimate_azure_resource_monthly_usd(resource_type, obj);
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
    let parsed = match val? {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    parsed.is_finite().then_some(parsed)
}

fn estimate_aws_eks_node_group_monthly_usd(obj: &serde_json::Map<String, Value>) -> f64 {
    let instance_type = obj
        .get("instance_types")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_str);

    let per_node_usd = instance_type
        .map(score_aws_instance_type)
        .unwrap_or(70.00);

    let desired_size = extract_first_object(obj.get("scaling_config"))
        .and_then(|sc| {
            sc.get("desired_size")
                .or_else(|| sc.get("min_size"))
                .and_then(Value::as_u64)
        })
        .or_else(|| obj.get("desired_size").and_then(Value::as_u64))
        .unwrap_or(1)
        .max(1) as f64;

    per_node_usd * desired_size
}

fn estimate_aws_ecs_service_monthly_usd(obj: &serde_json::Map<String, Value>) -> f64 {
    let desired_count = obj
        .get("desired_count")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .max(1) as f64;

    // Optional explicit Fargate CPU units (256..4096) / memory (MiB) if present; else baseline 0.5 vCPU / 1 GiB (~$18.14/mo).
    let per_task_usd = match (
        extract_f64(obj.get("cpu")),
        extract_f64(obj.get("memory")),
    ) {
        (Some(cpu_units), Some(mem_mib)) if cpu_units > 0.0 && mem_mib > 0.0 => {
            let vcpus = cpu_units / 1024.0;
            let mem_gib = mem_mib / 1024.0;
            // AWS Fargate Linux/x86_64 (~$0.04048/vCPU-hr + $0.004445/GB-hr) * 730h
            (vcpus * 29.55) + (mem_gib * 3.24)
        }
        _ => 18.14,
    };

    per_task_usd * desired_count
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
    match lower.as_str() {
        // Graviton ARM64 exact monthly On-Demand pricing (730h/mo, us-east-1)
        "t4g.nano" => return 3.40,
        "t4g.micro" => return 6.81,
        "t4g.small" => return 13.62,
        "t4g.medium" => return 27.24,
        "t4g.large" => return 54.48,
        "t4g.xlarge" => return 108.96,
        "t4g.2xlarge" => return 217.92,
        "c7g.medium" => return 26.35,
        "c7g.large" => return 52.71,
        "c7g.xlarge" => return 105.41,
        "c7g.2xlarge" => return 210.82,
        "c7g.4xlarge" => return 421.65,
        "c7g.8xlarge" => return 843.30,
        "m7g.medium" => return 29.78,
        "m7g.large" => return 59.57,
        "m7g.xlarge" => return 119.14,
        "m7g.2xlarge" => return 238.27,
        "m7g.4xlarge" => return 476.54,
        "m7g.8xlarge" => return 953.09,
        _ => {}
    }

    let Some((family, size)) = lower.split_once('.') else {
        return 70.0;
    };

    let base_large_usd = if family == "t4g" {
        54.48
    } else if family.starts_with('t') {
        60.0
    } else if family == "c7g" || family == "c6g" || family == "c6gd" {
        52.71
    } else if family.starts_with('c') {
        62.0
    } else if family == "m7g" || family == "m6g" || family == "m6gd" {
        59.57
    } else if family == "r7g" || family == "r6g" {
        77.96
    } else if family.starts_with('r') || family.starts_with('x') {
        92.0
    } else if family == "i4g" {
        112.68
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
            .ok()
            .filter(|n| n.is_finite() && *n > 0.0)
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
                if let Some(vcpus) = parts[parts.len() - 1]
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite() && *v > 0.0)
                {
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
                let vcpus = parts[2]
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(2.0);
                let mem_mb = parts[3]
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(7680.0);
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

fn estimate_azure_resource_monthly_usd(
    resource_type: &str,
    obj: &serde_json::Map<String, Value>,
) -> f64 {
    let mut total = 0.0_f64;

    match resource_type {
        "azurerm_linux_virtual_machine"
        | "azurerm_windows_virtual_machine"
        | "azurerm_virtual_machine" => {
            let vm_size = obj
                .get("size")
                .or_else(|| obj.get("vm_size"))
                .and_then(Value::as_str)
                .unwrap_or("Standard_D2s_v5");
            total += score_azure_vm_size(vm_size);
        }
        "azurerm_linux_virtual_machine_scale_set" | "azurerm_windows_virtual_machine_scale_set" => {
            let vm_size = obj
                .get("sku")
                .or_else(|| obj.get("size"))
                .and_then(Value::as_str)
                .unwrap_or("Standard_L8s_v3");
            let instances = obj
                .get("instances")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .max(1) as f64;
            total += score_azure_vm_size(vm_size) * instances;
        }
        "azurerm_kubernetes_cluster" => {
            let tier_cost = match obj.get("sku_tier").and_then(Value::as_str) {
                Some(t) if t.eq_ignore_ascii_case("Premium") => 292.00,
                Some(t) if t.eq_ignore_ascii_case("Free") => 0.0,
                _ => 73.00,
            };
            total += tier_cost;

            if let Some(pool_obj) = extract_first_object(obj.get("default_node_pool")) {
                let vm_size = pool_obj
                    .get("vm_size")
                    .and_then(Value::as_str)
                    .unwrap_or("Standard_D4ds_v5");
                let count = pool_obj
                    .get("node_count")
                    .or_else(|| pool_obj.get("min_count"))
                    .and_then(Value::as_u64)
                    .unwrap_or(1)
                    .max(1) as f64;
                total += score_azure_vm_size(vm_size) * count;
            }
        }
        "azurerm_mssql_database" => {
            let sku = obj.get("sku_name").and_then(Value::as_str).unwrap_or("S0");
            total += score_azure_mssql_sku(sku);
            if let Some(gb) = extract_f64(obj.get("max_size_gb")) {
                total += gb.max(0.0) * 0.115;
            }
        }
        "azurerm_postgresql_flexible_server" => {
            let sku = obj
                .get("sku_name")
                .and_then(Value::as_str)
                .unwrap_or("GP_Standard_D2ds_v4");
            let mut db_cost = score_azure_postgres_sku(sku);
            if obj.get("high_availability").is_some_and(|v| match v {
                Value::Bool(b) => *b,
                Value::Object(m) => !m.is_empty(),
                Value::Array(a) => !a.is_empty(),
                _ => false,
            }) {
                db_cost *= 2.0;
            }
            total += db_cost;
            if let Some(mb) = extract_f64(obj.get("storage_mb")) {
                total += (mb.max(0.0) / 1024.0) * 0.115;
            }
        }
        "azurerm_managed_disk" => {
            if let Some(gb) = extract_f64(obj.get("disk_size_gb")) {
                total += gb.max(0.0) * 0.12;
            }
        }
        _ => {}
    }

    total
}

fn extract_first_object(val: Option<&Value>) -> Option<&serde_json::Map<String, Value>> {
    match val? {
        Value::Object(map) => Some(map),
        Value::Array(arr) => arr.first().and_then(Value::as_object),
        _ => None,
    }
}

fn score_azure_vm_size(size: &str) -> f64 {
    let trimmed = size.trim();
    match trimmed {
        "Standard_B1s" => 7.59,
        "Standard_B1ms" => 15.18,
        "Standard_B2s" => 30.37,
        "Standard_B2ms" => 60.74,
        "Standard_D2s_v5" | "Standard_D2ds_v5" | "Standard_D2s_v3" => 83.22,
        "Standard_D4s_v5" | "Standard_D4ds_v5" | "Standard_D4s_v3" => 166.44,
        "Standard_D8s_v5" | "Standard_D8ds_v5" => 332.88,
        "Standard_L8s_v3" => 455.52,
        "Standard_L16s_v3" => 911.04,
        "Standard_L32s_v3" => 1822.08,
        _ => {
            let lower = trimmed.to_ascii_lowercase();
            let stripped = lower.strip_prefix("standard_").unwrap_or(&lower);
            let family_char = stripped.chars().next().unwrap_or('d');
            let vcpus: f64 = stripped
                .chars()
                .skip_while(|c| !c.is_ascii_digit())
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .parse()
                .unwrap_or(2.0);
            let per_vcpu = match family_char {
                'b' => 15.18,
                'f' => 31.00,
                'e' => 52.50,
                'l' => 56.94,
                'n' => 220.00,
                _ => 41.61,
            };
            vcpus * per_vcpu
        }
    }
}

fn score_azure_mssql_sku(sku: &str) -> f64 {
    let upper = sku.trim().to_ascii_uppercase();
    match upper.as_str() {
        "BASIC" => 4.99,
        "S0" => 15.03,
        "S1" => 30.05,
        "S2" => 75.13,
        "S3" => 150.26,
        "P1" => 465.00,
        "P2" => 930.00,
        _ => {
            let vcores: f64 = upper
                .rsplit('_')
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(2.0);
            if upper.starts_with("BC_") {
                vcores * 378.75
            } else {
                vcores * 186.225
            }
        }
    }
}

fn score_azure_postgres_sku(sku: &str) -> f64 {
    let trimmed = sku.trim();
    let stripped = trimmed
        .strip_prefix("B_")
        .or_else(|| trimmed.strip_prefix("GP_"))
        .or_else(|| trimmed.strip_prefix("MO_"))
        .unwrap_or(trimmed);
    score_azure_vm_size(stripped) * 1.45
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

    #[test]
    fn scores_azure_iam_nsg_and_sku_monthly_pricing_and_stateful_destruction() {
        let plan = r#"{
            "format_version": "1.2",
            "terraform_version": "1.8.8 (OpenTofu)",
            "resource_changes": [
                {
                    "address": "azurerm_role_assignment.oidc_reader",
                    "type": "azurerm_role_assignment",
                    "change": { "actions": ["create"], "before": null, "after": {} }
                },
                {
                    "address": "azurerm_network_security_group.fork_nsg",
                    "type": "azurerm_network_security_group",
                    "change": { "actions": ["update"], "before": {}, "after": {} }
                },
                {
                    "address": "azurerm_federated_identity_credential.gh_oidc",
                    "type": "azurerm_federated_identity_credential",
                    "change": { "actions": ["create"], "before": null, "after": {} }
                },
                {
                    "address": "azurerm_linux_virtual_machine.fork_node",
                    "type": "azurerm_linux_virtual_machine",
                    "change": {
                        "actions": ["create"],
                        "before": null,
                        "after": { "size": "Standard_L8s_v3" }
                    }
                },
                {
                    "address": "azurerm_kubernetes_cluster.main",
                    "type": "azurerm_kubernetes_cluster",
                    "change": {
                        "actions": ["create"],
                        "before": null,
                        "after": {
                            "sku_tier": "Standard",
                            "default_node_pool": [{ "vm_size": "Standard_D4ds_v5", "min_count": 2 }]
                        }
                    }
                },
                {
                    "address": "azurerm_mssql_database.orders",
                    "type": "azurerm_mssql_database",
                    "change": {
                        "actions": ["create"],
                        "before": null,
                        "after": { "sku_name": "GP_Gen5_4", "max_size_gb": 100 }
                    }
                },
                {
                    "address": "azurerm_postgresql_flexible_server.ledger",
                    "type": "azurerm_postgresql_flexible_server",
                    "change": {
                        "actions": ["create"],
                        "before": null,
                        "after": {
                            "sku_name": "GP_Standard_D4ds_v5",
                            "storage_mb": 65536,
                            "high_availability": [{ "mode": "ZoneRedundant" }]
                        }
                    }
                },
                {
                    "address": "azurerm_nat_gateway.egress",
                    "type": "azurerm_nat_gateway",
                    "change": { "actions": ["create"], "before": null, "after": {} }
                }
            ]
        }"#;

        let report = score_plan_json(plan, None).expect("azure plan valid");
        assert_eq!(report.engine, "opentofu");
        assert_eq!(report.actions.create, 7);
        assert_eq!(report.actions.update, 1);
        assert_eq!(
            report.iam_or_network_changes,
            vec![
                "azurerm_role_assignment.oidc_reader",
                "azurerm_network_security_group.fork_nsg",
                "azurerm_federated_identity_credential.gh_oidc",
            ]
        );
        assert_eq!(report.risk_floor, RiskLevel::High);
        assert!(report.passed_policy);
        assert!(report.estimated_monthly_delta_usd > 2000.0);

        // Stateful Azure PostgreSQL deletion triggers Critical risk floor & blocks policy
        let delete_plan = r#"{
            "terraform_version": "1.8.8 (OpenTofu)",
            "resource_changes": [
                {
                    "address": "azurerm_postgresql_flexible_server.ledger",
                    "type": "azurerm_postgresql_flexible_server",
                    "change": {
                        "actions": ["delete"],
                        "before": { "sku_name": "GP_Standard_D4ds_v5", "storage_mb": 32768 },
                        "after": null
                    }
                }
            ]
        }"#;
        let del_report = score_plan_json(delete_plan, None).expect("azure delete plan");
        assert_eq!(del_report.risk_floor, RiskLevel::Critical);
        assert!(!del_report.passed_policy);
        assert!(del_report.destructive_resources[0].contains("stateful:delete"));
    }
}
