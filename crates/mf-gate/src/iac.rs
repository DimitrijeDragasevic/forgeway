//! OpenTofu & Terraform `plan.json` blast-radius and policy scorer.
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
/// blast radius, destructive stateful mutations, and IAM/network sensitivity.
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
            }
            ClassifiedAction::Update => {
                counts.update += 1;
            }
            ClassifiedAction::Replace => {
                counts.replace += 1;
            }
            ClassifiedAction::Delete => {
                counts.delete += 1;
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

    let risk_floor = if stateful_destroyed_or_replaced {
        RiskLevel::Critical
    } else if !destructive_resources.is_empty()
        || !iam_or_network_changes.is_empty()
        || has_unknown_or_forget_action
    {
        RiskLevel::High
    } else if counts.update > 0 {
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
    }

    #[test]
    fn engine_hint_overrides_to_opentofu_and_scores_iam_and_action_counts() {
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
    }

    #[test]
    fn create_only_plan_is_low_and_update_raises_to_medium() {
        let create_plan = r#"{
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

        let create_report = score_plan_json(create_plan, None).expect("valid create plan");
        assert_eq!(create_report.engine, "terraform");
        assert_eq!(create_report.actions.create, 1);
        assert_eq!(create_report.risk_floor, RiskLevel::Low);
        assert!(create_report.passed_policy);

        let update_plan = r#"{
            "terraform_version": "1.9.1",
            "resource_changes": [
                {
                    "address": "google_compute_instance.analytics",
                    "type": "google_compute_instance",
                    "change": {
                        "actions": ["update"],
                        "before": { "machine_type": "n2-standard-4" },
                        "after": { "machine_type": "n2-standard-8" }
                    }
                }
            ]
        }"#;

        let update_report = score_plan_json(update_plan, None).expect("valid update plan");
        assert_eq!(update_report.actions.update, 1);
        assert_eq!(update_report.risk_floor, RiskLevel::Medium);
        assert!(update_report.passed_policy);
    }

    #[test]
    fn detects_rds_deletion_critical_blast_radius() {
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
    }

    #[test]
    fn rejects_malformed_plan_json() {
        assert!(score_plan_json("", None).is_err());
        assert!(score_plan_json("[]", None).is_err());
        assert!(score_plan_json("{not-json", None).is_err());
    }

    #[test]
    fn scores_azure_iam_nsg_and_stateful_destruction() {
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
