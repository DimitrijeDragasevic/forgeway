//! Brownfield AWS/GCP cloud inventory parser, `terraform.tfstate` v4 drift
//! detector, and injection-safe OpenTofu 1.8+ `import` + `resource` HCL codifier.

use crate::DriftError;
use fw_protocol::{CloudProvider, DriftAndImportReport, DriftFinding, DriftKind};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Canonical snapshot of a live cloud resource discovered from AWS Cloud Control,
/// GCP Cloud Asset Inventory, or a Forgeway brownfield inventory export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudResourceSnapshot {
    pub resource_type: String,
    pub resource_id: String,
    #[serde(default)]
    pub suggested_name: Option<String>,
    #[serde(default)]
    pub attributes: BTreeMap<String, Value>,
}

/// Read-only / provider-computed state fields that exist in `terraform.tfstate`
/// `instances[].attributes` and should not trigger drift solely by being omitted
/// from a live cloud inventory snapshot.
const STATE_METADATA_KEYS: &[&str] = &[
    "id",
    "arn",
    "function_arn",
    "creation_date",
    "last_modified",
    "self_link",
    "etag",
    "timeouts",
    "tags_all",
    "provisioning_state",
    "resource_guid",
];

/// Computed / read-only AWS provider attributes stripped from generated `import`
/// resource HCL stubs so `tofu plan` does not fail on read-only attribute assignments.
const READ_ONLY_IMPORT_ATTRIBUTES: &[&str] = &[
    "id",
    "arn",
    "function_arn",
    "creation_date",
    "last_modified",
    "etag",
    "repository_url",
    "domain_name",
    "hosted_zone_id",
    "status",
];

/// Parses a raw brownfield cloud inventory JSON payload into normalized
/// [`CloudResourceSnapshot`] records.
///
/// Supported input shapes:
/// 1. Forgeway inventory array (`[{ "resource_type": ..., "resource_id": ..., ... }]`)
///    or wrapper object (`{ "resources": [...] }`).
/// 2. AWS Cloud Control API `ListResources` / `GetResource` shapes
///    (`{ "TypeName": "AWS::S3::Bucket", "ResourceDescriptions": [...] }` or arrays thereof,
///    supporting `Properties` both as a stringified JSON object and an inline JSON object).
/// 3. GCP Cloud Asset Inventory shapes (`{ "assets": [...] }`, `{ "results": [...] }`,
///    or a top-level array of `{ "name": "//...", "assetType": "...googleapis.com/..." }`).
pub fn parse_cloud_inventory_json(
    raw_json: &str,
) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
    let root: Value = serde_json::from_str(raw_json)
        .map_err(|e| DriftError::InvalidInventoryJson(e.to_string()))?;

    let mut out = Vec::new();
    match &root {
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                parse_inventory_array_item(item, idx, &mut out)?;
            }
        }
        Value::Object(obj) => {
            if let Some(descs) = obj.get("ResourceDescriptions") {
                let arr = descs.as_array().ok_or_else(|| {
                    DriftError::InvalidInventoryJson(
                        "`ResourceDescriptions` must be a JSON array".to_string(),
                    )
                })?;
                let default_type = obj.get("TypeName").and_then(Value::as_str);
                for (idx, desc) in arr.iter().enumerate() {
                    out.push(parse_aws_resource_description(desc, default_type, idx)?);
                }
            } else if let Some(desc) = obj.get("ResourceDescription") {
                let default_type = obj.get("TypeName").and_then(Value::as_str);
                out.push(parse_aws_resource_description(desc, default_type, 0)?);
            } else if let Some(assets) = obj.get("assets").or_else(|| obj.get("results")) {
                let arr = assets.as_array().ok_or_else(|| {
                    DriftError::InvalidInventoryJson(
                        "GCP Cloud Asset Inventory `assets`/`results` must be a JSON array"
                            .to_string(),
                    )
                })?;
                for (idx, asset) in arr.iter().enumerate() {
                    out.push(parse_gcp_asset_entry(asset, idx)?);
                }
            } else if let Some(arm_items) = obj.get("value").or_else(|| obj.get("data")) {
                let arr = arm_items.as_array().ok_or_else(|| {
                    DriftError::InvalidInventoryJson(
                        "Azure Resource Graph / ARM `value`/`data` must be a JSON array"
                            .to_string(),
                    )
                })?;
                for (idx, entry) in arr.iter().enumerate() {
                    out.push(parse_azure_arm_entry(entry, idx)?);
                }
            } else if let Some(resources) = obj.get("resources") {
                let arr = resources.as_array().ok_or_else(|| {
                    DriftError::InvalidInventoryJson(
                        "`resources` field must be a JSON array".to_string(),
                    )
                })?;
                for (idx, item) in arr.iter().enumerate() {
                    parse_inventory_array_item(item, idx, &mut out)?;
                }
            } else {
                return Err(DriftError::InvalidInventoryJson(
                    "unrecognized inventory JSON object shape (expected `ResourceDescriptions`, `assets`, `results`, or `resources`)".to_string(),
                ));
            }
        }
        _ => {
            return Err(DriftError::InvalidInventoryJson(
                "inventory JSON root must be an array or object".to_string(),
            ));
        }
    }

    for snap in &out {
        validate_snapshot(snap)?;
    }

    Ok(out)
}

fn parse_inventory_array_item(
    item: &Value,
    idx: usize,
    out: &mut Vec<CloudResourceSnapshot>,
) -> Result<(), DriftError> {
    let obj = item.as_object().ok_or_else(|| {
        DriftError::InvalidInventoryJson(format!("inventory item #{idx} must be a JSON object"))
    })?;

    if let Some(descs) = obj.get("ResourceDescriptions") {
        let arr = descs.as_array().ok_or_else(|| {
            DriftError::InvalidInventoryJson(format!(
                "inventory item #{idx}: `ResourceDescriptions` must be an array"
            ))
        })?;
        let default_type = obj.get("TypeName").and_then(Value::as_str);
        for (sub_idx, desc) in arr.iter().enumerate() {
            out.push(parse_aws_resource_description(desc, default_type, sub_idx)?);
        }
        return Ok(());
    }

    if obj.contains_key("Identifier")
        && (obj.contains_key("TypeName") || obj.contains_key("Properties"))
    {
        let default_type = obj.get("TypeName").and_then(Value::as_str);
        out.push(parse_aws_resource_description(item, default_type, idx)?);
        return Ok(());
    }

    if obj.contains_key("assetType") || obj.contains_key("asset_type") {
        out.push(parse_gcp_asset_entry(item, idx)?);
        return Ok(());
    }

    if is_azure_arm_object(obj) {
        out.push(parse_azure_arm_entry(item, idx)?);
        return Ok(());
    }

    if obj.contains_key("resource_type") && obj.contains_key("resource_id") {
        let snap: CloudResourceSnapshot = serde_json::from_value(item.clone()).map_err(|e| {
            DriftError::InvalidInventoryJson(format!("invalid snapshot at index #{idx}: {e}"))
        })?;
        out.push(snap);
        return Ok(());
    }

    Err(DriftError::InvalidInventoryJson(format!(
        "inventory item #{idx} does not match Forgeway, AWS Cloud Control, GCP Cloud Asset, or Azure ARM shapes"
    )))
}

fn parse_aws_resource_description(
    desc: &Value,
    default_type_name: Option<&str>,
    idx: usize,
) -> Result<CloudResourceSnapshot, DriftError> {
    let obj = desc.as_object().ok_or_else(|| {
        DriftError::InvalidInventoryJson(format!(
            "AWS ResourceDescription #{idx} must be a JSON object"
        ))
    })?;

    let raw_type = obj
        .get("TypeName")
        .and_then(Value::as_str)
        .or(default_type_name)
        .ok_or_else(|| {
            DriftError::InvalidInventoryJson(format!(
                "AWS ResourceDescription #{idx} missing `TypeName`"
            ))
        })?;

    let resource_type = normalize_aws_resource_type(raw_type);

    let resource_id = obj
        .get("Identifier")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            DriftError::InvalidInventoryJson(format!(
                "AWS ResourceDescription #{idx} missing non-empty `Identifier`"
            ))
        })?
        .to_string();

    let raw_props: Map<String, Value> = match obj.get("Properties") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::String(s)) => {
            if s.trim().is_empty() {
                Map::new()
            } else {
                let parsed: Value = serde_json::from_str(s).map_err(|e| {
                    DriftError::InvalidInventoryJson(format!(
                        "AWS ResourceDescription #{idx} has invalid `Properties` JSON string: {e}"
                    ))
                })?;
                parsed.as_object().cloned().ok_or_else(|| {
                    DriftError::InvalidInventoryJson(format!(
                        "AWS ResourceDescription #{idx} `Properties` must decode to a JSON object"
                    ))
                })?
            }
        }
        Some(Value::Object(map)) => map.clone(),
        Some(_) => {
            return Err(DriftError::InvalidInventoryJson(format!(
                "AWS ResourceDescription #{idx} `Properties` must be a string or object"
            )));
        }
    };

    let mut attributes = BTreeMap::new();
    let mut suggested_name: Option<String> = None;

    for (k, v) in raw_props {
        if k == "Tags" || k == "tags" {
            if let Some(tag_map) = normalize_aws_tags(&v) {
                if let Some(Value::String(name_tag)) = tag_map.get("Name") {
                    if !name_tag.trim().is_empty() {
                        suggested_name = Some(name_tag.trim().to_string());
                    }
                }
                attributes.insert("tags".to_string(), Value::Object(tag_map));
                continue;
            }
        }
        if suggested_name.is_none()
            && matches!(
                k.as_str(),
                "Name"
                    | "BucketName"
                    | "RoleName"
                    | "ClusterName"
                    | "FunctionName"
                    | "DBInstanceIdentifier"
            )
        {
            if let Value::String(s) = &v {
                if !s.trim().is_empty() {
                    suggested_name = Some(s.trim().to_string());
                }
            }
        }

        let snake_key = to_snake_case(&k);
        if snake_key != "id" && !snake_key.is_empty() {
            attributes.insert(snake_key, normalize_nested_keys(&v));
        }
    }

    if suggested_name.is_none() {
        suggested_name = Some(resource_id.clone());
    }

    Ok(CloudResourceSnapshot {
        resource_type,
        resource_id,
        suggested_name,
        attributes,
    })
}

fn normalize_aws_tags(val: &Value) -> Option<Map<String, Value>> {
    match val {
        Value::Array(items) => {
            let mut map = Map::new();
            for item in items {
                let obj = item.as_object()?;
                let key = obj.get("Key").or_else(|| obj.get("key"))?.as_str()?;
                let value = obj.get("Value").or_else(|| obj.get("value"))?;
                map.insert(key.to_string(), value.clone());
            }
            Some(map)
        }
        Value::Object(map) => Some(map.clone()),
        _ => None,
    }
}

fn parse_gcp_asset_entry(asset: &Value, idx: usize) -> Result<CloudResourceSnapshot, DriftError> {
    let obj = asset.as_object().ok_or_else(|| {
        DriftError::InvalidInventoryJson(format!("GCP asset #{idx} must be a JSON object"))
    })?;

    let raw_asset_type = obj
        .get("assetType")
        .or_else(|| obj.get("asset_type"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            DriftError::InvalidInventoryJson(format!("GCP asset #{idx} missing `assetType`"))
        })?;

    let resource_type = normalize_gcp_asset_type(raw_asset_type);

    let raw_name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            DriftError::InvalidInventoryJson(format!("GCP asset #{idx} missing non-empty `name`"))
        })?;

    let resource_id = normalize_gcp_asset_name(raw_name);

    let mut attributes = BTreeMap::new();
    let mut suggested_name: Option<String> = obj
        .get("displayName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    if let Some(res_obj) = obj.get("resource").and_then(Value::as_object) {
        if let Some(loc) = res_obj.get("location").and_then(Value::as_str) {
            if !loc.trim().is_empty() {
                attributes.insert("location".to_string(), Value::String(loc.to_string()));
            }
        }
        if let Some(data_obj) = res_obj.get("data").and_then(Value::as_object) {
            for (k, v) in data_obj {
                if k == "name" {
                    if let Some(s) = v.as_str() {
                        if suggested_name.is_none() && !s.trim().is_empty() {
                            suggested_name = Some(s.trim().to_string());
                        }
                    }
                }
                let snake = to_snake_case(k);
                if !matches!(snake.as_str(), "id" | "self_link" | "etag" | "kind")
                    && !snake.is_empty()
                {
                    let normalized_val =
                        if matches!(snake.as_str(), "labels" | "tags" | "annotations") {
                            v.clone()
                        } else {
                            normalize_nested_keys(v)
                        };
                    attributes.insert(snake, normalized_val);
                }
            }
        }
    }

    if let Some(extra) = obj.get("additionalAttributes").and_then(Value::as_object) {
        for (k, v) in extra {
            let snake = to_snake_case(k);
            if snake != "id" && !snake.is_empty() {
                attributes
                    .entry(snake)
                    .or_insert_with(|| normalize_nested_keys(v));
            }
        }
    }

    if let Some(loc) = obj.get("location").and_then(Value::as_str) {
        if !loc.trim().is_empty() {
            attributes
                .entry("location".to_string())
                .or_insert_with(|| Value::String(loc.to_string()));
        }
    }
    if let Some(labels) = obj.get("labels").and_then(Value::as_object) {
        attributes
            .entry("labels".to_string())
            .or_insert_with(|| Value::Object(labels.clone()));
    }

    if suggested_name.is_none() {
        let tail = resource_id.rsplit('/').next().unwrap_or(&resource_id);
        if !tail.is_empty() {
            suggested_name = Some(tail.to_string());
        }
    }

    Ok(CloudResourceSnapshot {
        resource_type,
        resource_id,
        suggested_name,
        attributes,
    })
}

fn normalize_nested_keys(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                out.insert(to_snake_case(k), normalize_nested_keys(v));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(normalize_nested_keys).collect()),
        other => other.clone(),
    }
}

/// Converts AWS CloudFormation / Cloud Control type names (e.g. `AWS::S3::Bucket`,
/// `AWS::EC2::VPC`) into OpenTofu `aws_*` resource types while preserving already
/// normalized `aws_*` names verbatim.
pub fn normalize_aws_resource_type(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.contains("::") {
        return trimmed.to_string();
    }
    match trimmed {
        "AWS::EC2::VPC" => return "aws_vpc".to_string(),
        "AWS::EC2::Subnet" => return "aws_subnet".to_string(),
        "AWS::EC2::Instance" => return "aws_instance".to_string(),
        "AWS::EC2::SecurityGroup" => return "aws_security_group".to_string(),
        "AWS::EC2::InternetGateway" => return "aws_internet_gateway".to_string(),
        "AWS::EC2::NatGateway" => return "aws_nat_gateway".to_string(),
        "AWS::EC2::RouteTable" => return "aws_route_table".to_string(),
        "AWS::EC2::EIP" => return "aws_eip".to_string(),
        "AWS::EC2::Volume" => return "aws_ebs_volume".to_string(),
        "AWS::EC2::LaunchTemplate" => return "aws_launch_template".to_string(),
        "AWS::RDS::DBInstance" => return "aws_db_instance".to_string(),
        "AWS::RDS::DBCluster" => return "aws_rds_cluster".to_string(),
        "AWS::RDS::DBSubnetGroup" => return "aws_db_subnet_group".to_string(),
        "AWS::EKS::Nodegroup" => return "aws_eks_node_group".to_string(),
        "AWS::Logs::LogGroup" => return "aws_cloudwatch_log_group".to_string(),
        "AWS::Route53::HostedZone" => return "aws_route53_zone".to_string(),
        "AWS::IAM::OIDCProvider" => return "aws_iam_openid_connect_provider".to_string(),
        "AWS::Lambda::Url" => return "aws_lambda_function_url".to_string(),
        "AWS::CertificateManager::Certificate" => return "aws_acm_certificate".to_string(),
        _ => {}
    }

    let parts: Vec<&str> = trimmed.split("::").collect();
    if parts.len() == 3 && parts[0].eq_ignore_ascii_case("aws") {
        let svc = match parts[1] {
            "DynamoDB" => "dynamodb".to_string(),
            "ElastiCache" => "elasticache".to_string(),
            "CloudFront" => "cloudfront".to_string(),
            "CloudWatch" => "cloudwatch".to_string(),
            "SecretsManager" => "secretsmanager".to_string(),
            "AutoScaling" => "autoscaling".to_string(),
            "ApiGatewayV2" => "apigatewayv2".to_string(),
            "OpenSearchService" => "opensearch".to_string(),
            other => to_snake_case(other),
        };
        let kind = to_snake_case(parts[2]);
        return format!("aws_{svc}_{kind}");
    }

    parts
        .iter()
        .map(|p| to_snake_case(p))
        .collect::<Vec<_>>()
        .join("_")
}

/// Converts GCP Cloud Asset Inventory `assetType` strings (e.g.
/// `storage.googleapis.com/Bucket`, `compute.googleapis.com/Network`) into
/// OpenTofu `google_*` resource types while preserving already normalized names.
pub fn normalize_gcp_asset_type(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.contains('/') {
        return trimmed.to_string();
    }
    match trimmed {
        "sqladmin.googleapis.com/Instance" => return "google_sql_database_instance".to_string(),
        "iam.googleapis.com/ServiceAccount" => return "google_service_account".to_string(),
        "iam.googleapis.com/Role" => return "google_project_iam_custom_role".to_string(),
        "run.googleapis.com/Service" => return "google_cloud_run_v2_service".to_string(),
        _ => {}
    }

    if let Some((host, kind)) = trimmed.split_once('/') {
        let raw_svc = host.strip_suffix(".googleapis.com").unwrap_or(host);
        let svc = match raw_svc {
            "cloudkms" => "kms".to_string(),
            "secretmanager" => "secret_manager".to_string(),
            "artifactregistry" => "artifact_registry".to_string(),
            "sqladmin" => "sql".to_string(),
            other => to_snake_case(other),
        };
        let kind_snake = to_snake_case(kind);
        return format!("google_{svc}_{kind_snake}");
    }

    to_snake_case(trimmed)
}

fn normalize_gcp_asset_name(raw_name: &str) -> String {
    if let Some(rest) = raw_name.strip_prefix("//") {
        if let Some((_host, path)) = rest.split_once('/') {
            if !path.is_empty() {
                return path.to_string();
            }
        }
    }
    raw_name.to_string()
}

fn is_azure_arm_object(obj: &Map<String, Value>) -> bool {
    let has_arm_id = obj.get("id").and_then(Value::as_str).is_some_and(|s| {
        s.trim_start()
            .to_ascii_lowercase()
            .starts_with("/subscriptions/")
    });
    let has_ms_type = obj.get("type").and_then(Value::as_str).is_some_and(|t| {
        t.trim_start()
            .to_ascii_lowercase()
            .starts_with("microsoft.")
    });
    has_arm_id || has_ms_type
}

fn parse_azure_arm_entry(entry: &Value, idx: usize) -> Result<CloudResourceSnapshot, DriftError> {
    let obj = entry.as_object().ok_or_else(|| {
        DriftError::InvalidInventoryJson(format!("Azure ARM resource #{idx} must be a JSON object"))
    })?;

    let raw_type = obj
        .get("type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            DriftError::InvalidInventoryJson(format!("Azure ARM resource #{idx} missing `type`"))
        })?;
    let resource_type = normalize_azure_resource_type(raw_type);

    let resource_id = obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            DriftError::InvalidInventoryJson(format!(
                "Azure ARM resource #{idx} missing non-empty `id`"
            ))
        })?
        .to_string();

    let mut attributes = BTreeMap::new();
    let mut suggested_name: Option<String> = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    if let Some(name_str) = &suggested_name {
        attributes.insert("name".to_string(), Value::String(name_str.clone()));
    }

    if let Some(loc) = obj.get("location").and_then(Value::as_str) {
        if !loc.trim().is_empty() {
            attributes.insert(
                "location".to_string(),
                Value::String(loc.trim().to_string()),
            );
        }
    }

    if let Some(rg) = obj
        .get("resourceGroup")
        .or_else(|| obj.get("resource_group_name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        attributes.insert(
            "resource_group_name".to_string(),
            Value::String(rg.to_string()),
        );
    } else if let Some(rg) = extract_azure_resource_group(&resource_id) {
        attributes.insert("resource_group_name".to_string(), Value::String(rg));
    }

    if let Some(tags) = obj.get("tags").and_then(Value::as_object) {
        attributes.insert("tags".to_string(), Value::Object(tags.clone()));
    }

    if let Some(sku) = obj.get("sku") {
        match sku {
            Value::String(s) if !s.trim().is_empty() => {
                attributes.insert("sku_name".to_string(), Value::String(s.trim().to_string()));
            }
            Value::Object(sku_map) => {
                if let Some(sku_name) = sku_map.get("name").and_then(Value::as_str) {
                    attributes.insert("sku_name".to_string(), Value::String(sku_name.to_string()));
                }
                if let Some(tier) = sku_map.get("tier").and_then(Value::as_str) {
                    attributes.insert("sku_tier".to_string(), Value::String(tier.to_string()));
                }
            }
            _ => {}
        }
    }

    if let Some(props) = obj.get("properties").and_then(Value::as_object) {
        for (k, v) in props {
            let snake = to_snake_case(k);
            if !matches!(
                snake.as_str(),
                "id" | "etag" | "provisioning_state" | "resource_guid"
            ) && !snake.is_empty()
            {
                attributes.insert(snake, normalize_nested_keys(v));
            }
        }
    }

    if suggested_name.is_none() {
        if let Some(tail) = resource_id.rsplit('/').next().filter(|s| !s.is_empty()) {
            suggested_name = Some(tail.to_string());
        }
    }

    Ok(CloudResourceSnapshot {
        resource_type,
        resource_id,
        suggested_name,
        attributes,
    })
}

fn extract_azure_resource_group(arm_id: &str) -> Option<String> {
    let segs: Vec<&str> = arm_id.split('/').collect();
    for pair in segs.windows(2) {
        if pair[0].eq_ignore_ascii_case("resourceGroups") && !pair[1].is_empty() {
            return Some(pair[1].to_string());
        }
    }
    None
}

/// Converts Azure Resource Manager (`Microsoft.<Provider>/<resourceType>`) type strings
/// into OpenTofu `azurerm_*` resource types while preserving already normalized `azurerm_*` names.
pub fn normalize_azure_resource_type(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.contains('/') {
        return trimmed.to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "microsoft.storage/storageaccounts" => return "azurerm_storage_account".to_string(),
        "microsoft.network/virtualnetworks" => return "azurerm_virtual_network".to_string(),
        "microsoft.network/virtualnetworks/subnets" => return "azurerm_subnet".to_string(),
        "microsoft.network/networksecuritygroups" => {
            return "azurerm_network_security_group".to_string()
        }
        "microsoft.network/natgateways" => return "azurerm_nat_gateway".to_string(),
        "microsoft.network/publicipaddresses" => return "azurerm_public_ip".to_string(),
        "microsoft.network/loadbalancers" => return "azurerm_lb".to_string(),
        "microsoft.containerservice/managedclusters" => {
            return "azurerm_kubernetes_cluster".to_string()
        }
        "microsoft.compute/virtualmachines" => return "azurerm_linux_virtual_machine".to_string(),
        "microsoft.compute/virtualmachinescalesets" => {
            return "azurerm_linux_virtual_machine_scale_set".to_string()
        }
        "microsoft.compute/disks" => return "azurerm_managed_disk".to_string(),
        "microsoft.sql/servers" => return "azurerm_mssql_server".to_string(),
        "microsoft.sql/servers/databases" => return "azurerm_mssql_database".to_string(),
        "microsoft.dbforpostgresql/flexibleservers" => {
            return "azurerm_postgresql_flexible_server".to_string()
        }
        "microsoft.managedidentity/userassignedidentities" => {
            return "azurerm_user_assigned_identity".to_string()
        }
        "microsoft.keyvault/vaults" => return "azurerm_key_vault".to_string(),
        "microsoft.containerregistry/registries" => {
            return "azurerm_container_registry".to_string()
        }
        _ => {}
    }

    if let Some((provider_ns, kind_path)) = trimmed.split_once('/') {
        let svc_raw = provider_ns
            .strip_prefix("Microsoft.")
            .or_else(|| provider_ns.strip_prefix("microsoft."))
            .unwrap_or(provider_ns);
        let svc = to_snake_case(svc_raw);
        let last_kind = kind_path.rsplit('/').next().unwrap_or(kind_path);
        let singular = last_kind
            .strip_suffix("ies")
            .map(|stem| format!("{stem}y"))
            .or_else(|| last_kind.strip_suffix('s').map(ToOwned::to_owned))
            .unwrap_or_else(|| last_kind.to_string());
        let kind_snake = to_snake_case(&singular);
        return format!("azurerm_{svc}_{kind_snake}");
    }

    to_snake_case(trimmed)
}

fn to_snake_case(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len() + 4);
    for (i, &ch) in chars.iter().enumerate() {
        if ch.is_ascii_uppercase() {
            if i > 0 {
                let prev = chars[i - 1];
                let next_is_lower = chars.get(i + 1).is_some_and(|c| c.is_ascii_lowercase());
                if prev.is_ascii_lowercase()
                    || prev.is_ascii_digit()
                    || (prev.is_ascii_uppercase() && next_is_lower)
                {
                    out.push('_');
                }
            }
            out.push(ch.to_ascii_lowercase());
        } else if ch == '-' || ch == ' ' || ch == '.' || ch == '/' {
            if !out.ends_with('_') && !out.is_empty() {
                out.push('_');
            }
        } else {
            out.push(ch);
        }
    }
    out.trim_matches('_').to_string()
}

fn is_valid_hcl_type_ident(ident: &str) -> bool {
    let bytes = ident.as_bytes();
    if bytes.is_empty() || bytes.len() > 128 || !bytes[0].is_ascii_alphabetic() {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
}

fn validate_snapshot(snap: &CloudResourceSnapshot) -> Result<(), DriftError> {
    if !is_valid_hcl_type_ident(&snap.resource_type) {
        return Err(DriftError::InvalidResource(format!(
            "invalid or unsafe HCL resource_type `{}`",
            snap.resource_type
        )));
    }
    if snap.resource_id.trim().is_empty() {
        return Err(DriftError::InvalidResource(format!(
            "resource `{}` has an empty resource_id",
            snap.resource_type
        )));
    }
    if snap.resource_id.contains('\0') {
        return Err(DriftError::InvalidResource(format!(
            "resource `{}` contains NUL byte in resource_id",
            snap.resource_type
        )));
    }
    Ok(())
}

/// Sanitizes an arbitrary resource name or cloud identifier into a strictly
/// injection-safe OpenTofu HCL local resource name matching `^[a-z_][a-z0-9_]*$`.
pub fn sanitize_hcl_identifier(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(64) + 2);
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() {
            out.push((b as char).to_ascii_lowercase());
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
        if out.len() >= 60 {
            break;
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        return "imported_resource".to_string();
    }
    if trimmed.as_bytes()[0].is_ascii_digit() {
        format!("r_{trimmed}")
    } else {
        trimmed.to_string()
    }
}

/// Escapes an arbitrary UTF-8 string into an injection-safe HCL2 string literal
/// body (neutralizing quotes, backslashes, newlines, control chars, `${...}`
/// interpolations, and `%{...}` template directives).
pub fn escape_hcl_string(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len() + 8);
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '$' if chars.get(i + 1) == Some(&'{') => {
                out.push_str("$${");
                i += 2;
                continue;
            }
            '%' if chars.get(i + 1) == Some(&'{') => {
                out.push_str("%%{");
                i += 2;
                continue;
            }
            c if c.is_control() => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
        i += 1;
    }
    out
}

#[derive(Debug, Clone)]
struct StateManagedInstance {
    resource_type: String,
    name: String,
    resource_id: String,
    address: String,
    attributes: Map<String, Value>,
}

fn parse_tfstate_v4(tfstate_json: &str) -> Result<Vec<StateManagedInstance>, DriftError> {
    let root: Value = serde_json::from_str(tfstate_json)
        .map_err(|e| DriftError::InvalidStateJson(e.to_string()))?;

    let root_obj = root.as_object().ok_or_else(|| {
        DriftError::InvalidStateJson("tfstate root must be a JSON object".to_string())
    })?;

    if let Some(ver) = root_obj.get("version") {
        let ver_num = ver.as_u64().ok_or_else(|| {
            DriftError::InvalidStateJson("`version` in tfstate must be an integer".to_string())
        })?;
        if ver_num < 3 {
            return Err(DriftError::InvalidStateJson(format!(
                "unsupported legacy tfstate version {ver_num} (expected v4)"
            )));
        }
    }

    let Some(resources_val) = root_obj.get("resources") else {
        return Ok(Vec::new());
    };
    let resources = resources_val.as_array().ok_or_else(|| {
        DriftError::InvalidStateJson("`resources` in tfstate must be a JSON array".to_string())
    })?;

    let mut managed = Vec::new();
    for (r_idx, res) in resources.iter().enumerate() {
        let res_obj = res.as_object().ok_or_else(|| {
            DriftError::InvalidStateJson(format!("resource #{r_idx} in tfstate must be an object"))
        })?;

        let mode = res_obj
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("managed");
        if mode != "managed" {
            continue;
        }

        let res_type = res_obj
            .get("type")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                DriftError::InvalidStateJson(format!(
                    "managed resource #{r_idx} in tfstate missing `type`"
                ))
            })?;

        let res_name = res_obj
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                DriftError::InvalidStateJson(format!(
                    "managed resource #{r_idx} in tfstate missing `name`"
                ))
            })?;

        let module_prefix = res_obj
            .get("module")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty());

        let base_addr = match module_prefix {
            Some(m) => format!("{m}.{res_type}.{res_name}"),
            None => format!("{res_type}.{res_name}"),
        };

        let Some(instances_val) = res_obj.get("instances") else {
            continue;
        };
        let instances = instances_val.as_array().ok_or_else(|| {
            DriftError::InvalidStateJson(format!(
                "`instances` on `{base_addr}` must be a JSON array"
            ))
        })?;

        for (i_idx, inst) in instances.iter().enumerate() {
            let inst_obj = inst.as_object().ok_or_else(|| {
                DriftError::InvalidStateJson(format!(
                    "instance #{i_idx} of `{base_addr}` must be a JSON object"
                ))
            })?;

            let attrs = match inst_obj
                .get("attributes")
                .or_else(|| inst_obj.get("attributes_flat"))
            {
                Some(Value::Object(m)) => m.clone(),
                None | Some(Value::Null) => Map::new(),
                _ => {
                    return Err(DriftError::InvalidStateJson(format!(
                        "`attributes` on `{base_addr}` instance #{i_idx} must be a JSON object"
                    )));
                }
            };

            let resource_id = extract_state_instance_id(&attrs).ok_or_else(|| {
                DriftError::InvalidStateJson(format!(
                    "`{base_addr}` instance #{i_idx} missing `attributes.id`"
                ))
            })?;

            let address = match inst_obj.get("index_key") {
                Some(Value::Number(n)) => format!("{base_addr}[{n}]"),
                Some(Value::String(s)) => format!("{base_addr}[\"{}\"]", escape_hcl_string(s)),
                _ => base_addr.clone(),
            };

            managed.push(StateManagedInstance {
                resource_type: res_type.to_string(),
                name: res_name.to_string(),
                resource_id,
                address,
                attributes: attrs,
            });
        }
    }

    Ok(managed)
}

fn extract_state_instance_id(attrs: &Map<String, Value>) -> Option<String> {
    for key in ["id", "self_link", "arn", "name"] {
        if let Some(v) = attrs.get(key) {
            match v {
                Value::String(s) if !s.trim().is_empty() => return Some(s.clone()),
                Value::Number(n) => return Some(n.to_string()),
                _ => {}
            }
        }
    }
    None
}

/// Compares live cloud resource snapshots against an optional OpenTofu / Terraform
/// `terraform.tfstate` v4 JSON payload and generates injection-safe OpenTofu 1.8+
/// `import` + `resource` HCL blocks for every unmanaged cloud resource.
pub fn detect_drift_and_generate_imports(
    provider: CloudProvider,
    live_cloud: &[CloudResourceSnapshot],
    tfstate_json: Option<&str>,
) -> Result<DriftAndImportReport, DriftError> {
    for snap in live_cloud {
        validate_snapshot(snap)?;
    }

    let state_instances = match tfstate_json {
        Some(raw) => parse_tfstate_v4(raw)?,
        None => Vec::new(),
    };

    let mut state_index: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut used_addresses: BTreeSet<(String, String)> = BTreeSet::new();
    for (idx, inst) in state_instances.iter().enumerate() {
        state_index
            .entry((inst.resource_type.clone(), inst.resource_id.clone()))
            .or_insert(idx);
        used_addresses.insert((inst.resource_type.clone(), inst.name.clone()));
    }

    let mut matched_state_indices = BTreeSet::new();
    let mut findings = Vec::new();
    let mut hcl_blocks = Vec::new();

    for snap in live_cloud {
        let lookup_key = (snap.resource_type.clone(), snap.resource_id.clone());
        if let Some(&state_idx) = state_index.get(&lookup_key) {
            matched_state_indices.insert(state_idx);
            let state_inst = &state_instances[state_idx];
            let changed_attributes =
                compute_changed_attributes(&snap.attributes, &state_inst.attributes);
            if !changed_attributes.is_empty() {
                findings.push(DriftFinding {
                    resource_type: snap.resource_type.clone(),
                    resource_id: snap.resource_id.clone(),
                    address: state_inst.address.clone(),
                    kind: DriftKind::ModifiedInCloud,
                    changed_attributes,
                });
            }
        } else {
            let inferred_name = snap.suggested_name.as_deref().unwrap_or_else(|| {
                if snap.resource_id.starts_with("/subscriptions/") {
                    snap.resource_id
                        .rsplit('/')
                        .next()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&snap.resource_id)
                } else {
                    &snap.resource_id
                }
            });
            let base_name = sanitize_hcl_identifier(inferred_name);
            let safe_name =
                allocate_unique_hcl_name(&snap.resource_type, &base_name, &mut used_addresses);
            let address = format!("{}.{safe_name}", snap.resource_type);

            hcl_blocks.push(render_import_and_resource_hcl(snap, &safe_name)?);

            findings.push(DriftFinding {
                resource_type: snap.resource_type.clone(),
                resource_id: snap.resource_id.clone(),
                address,
                kind: DriftKind::UnmanagedInCloud,
                changed_attributes: Vec::new(),
            });
        }
    }

    for (idx, state_inst) in state_instances.iter().enumerate() {
        if !matched_state_indices.contains(&idx) {
            findings.push(DriftFinding {
                resource_type: state_inst.resource_type.clone(),
                resource_id: state_inst.resource_id.clone(),
                address: state_inst.address.clone(),
                kind: DriftKind::MissingFromCloud,
                changed_attributes: Vec::new(),
            });
        }
    }

    let generated_import_hcl = hcl_blocks.join("\n\n");
    let zero_diff_ready = findings
        .iter()
        .all(|f| f.kind == DriftKind::UnmanagedInCloud);

    Ok(DriftAndImportReport {
        provider,
        scanned_resources: live_cloud.len(),
        findings,
        generated_import_hcl,
        zero_diff_ready,
    })
}

fn allocate_unique_hcl_name(
    resource_type: &str,
    base_name: &str,
    used: &mut BTreeSet<(String, String)>,
) -> String {
    let candidate = (resource_type.to_string(), base_name.to_string());
    if used.insert(candidate) {
        return base_name.to_string();
    }
    let mut suffix = 2usize;
    loop {
        let numbered = format!("{base_name}_{suffix}");
        if used.insert((resource_type.to_string(), numbered.clone())) {
            return numbered;
        }
        suffix += 1;
    }
}

fn compute_changed_attributes(
    live_attrs: &BTreeMap<String, Value>,
    state_attrs: &Map<String, Value>,
) -> Vec<String> {
    let mut changed = BTreeSet::new();

    for (key, live_val) in live_attrs {
        if STATE_METADATA_KEYS.contains(&key.as_str()) {
            continue;
        }
        match state_attrs.get(key) {
            Some(state_val) => {
                if !json_values_semantically_equal(live_val, state_val) {
                    changed.insert(key.clone());
                }
            }
            None => {
                if !live_val.is_null() {
                    changed.insert(key.clone());
                }
            }
        }
    }

    changed.into_iter().collect()
}

fn json_values_semantically_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(na), Value::Number(nb)) => {
            if na == nb {
                true
            } else if let (Some(fa), Some(fb)) = (na.as_f64(), nb.as_f64()) {
                (fa - fb).abs() <= f64::EPSILON
            } else {
                false
            }
        }
        (Value::Object(ma), Value::Object(mb)) => {
            ma.len() == mb.len()
                && ma.iter().all(|(k, va)| {
                    mb.get(k)
                        .is_some_and(|vb| json_values_semantically_equal(va, vb))
                })
        }
        (Value::Array(aa), Value::Array(ab)) => {
            aa.len() == ab.len()
                && aa
                    .iter()
                    .zip(ab.iter())
                    .all(|(va, vb)| json_values_semantically_equal(va, vb))
        }
        _ => a == b,
    }
}

fn render_import_and_resource_hcl(
    snap: &CloudResourceSnapshot,
    safe_name: &str,
) -> Result<String, DriftError> {
    let resource_type = &snap.resource_type;
    let escaped_id = escape_hcl_string(&snap.resource_id);

    let mut buf = String::new();
    buf.push_str("import {\n");
    buf.push_str(&format!("  to = {resource_type}.{safe_name}\n"));
    buf.push_str(&format!("  id = \"{escaped_id}\"\n"));
    buf.push_str("}\n\n");

    buf.push_str(&format!(
        "resource \"{resource_type}\" \"{safe_name}\" {{\n"
    ));
    let mut rendered_any = false;
    for (raw_key, val) in &snap.attributes {
        if READ_ONLY_IMPORT_ATTRIBUTES.contains(&raw_key.as_str()) || val.is_null() {
            continue;
        }
        let attr_key = sanitize_hcl_attr_key(raw_key)?;
        let rendered_val = render_hcl_value(val, 1);
        buf.push_str(&format!("  {attr_key} = {rendered_val}\n"));
        rendered_any = true;
    }
    if !rendered_any {
        buf.push_str("  lifecycle {\n    prevent_destroy = false\n  }\n");
    }
    buf.push('}');

    Ok(buf)
}

fn sanitize_hcl_attr_key(raw_key: &str) -> Result<String, DriftError> {
    if is_simple_hcl_ident(raw_key) {
        return Ok(raw_key.to_string());
    }
    let sanitized = sanitize_hcl_identifier(raw_key);
    if sanitized.is_empty() {
        return Err(DriftError::InvalidResource(format!(
            "invalid HCL attribute key `{raw_key}`"
        )));
    }
    Ok(sanitized)
}

fn is_simple_hcl_ident(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_') {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
}

fn render_hcl_value(val: &Value, indent_depth: usize) -> String {
    match val {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            if let Some(f) = n.as_f64() {
                if !f.is_finite() {
                    return "0".to_string();
                }
            }
            n.to_string()
        }
        Value::String(s) => format!("\"{}\"", escape_hcl_string(s)),
        Value::Array(items) => {
            if items.is_empty() {
                "[]".to_string()
            } else {
                let inner: Vec<String> = items
                    .iter()
                    .map(|item| render_hcl_value(item, indent_depth + 1))
                    .collect();
                format!("[{}]", inner.join(", "))
            }
        }
        Value::Object(map) => {
            if map.is_empty() {
                "{}".to_string()
            } else {
                let inner_pad = "  ".repeat(indent_depth + 1);
                let close_pad = "  ".repeat(indent_depth);
                // Sort map keys via BTreeMap for deterministic HCL output
                let sorted: BTreeMap<&str, &Value> =
                    map.iter().map(|(k, v)| (k.as_str(), v)).collect();
                let mut lines = Vec::with_capacity(sorted.len());
                for (k, v) in sorted {
                    let formatted_key = if is_simple_hcl_ident(k) {
                        k.to_string()
                    } else {
                        format!("\"{}\"", escape_hcl_string(k))
                    };
                    let formatted_val = render_hcl_value(v, indent_depth + 1);
                    lines.push(format!("{inner_pad}{formatted_key} = {formatted_val}"));
                }
                format!("{{\n{}\n{close_pad}}}", lines.join("\n"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalizes_aws_and_gcp_resource_type_identifiers() {
        assert_eq!(
            normalize_aws_resource_type("AWS::S3::Bucket"),
            "aws_s3_bucket"
        );
        assert_eq!(normalize_aws_resource_type("AWS::EC2::VPC"), "aws_vpc");
        assert_eq!(
            normalize_aws_resource_type("AWS::RDS::DBInstance"),
            "aws_db_instance"
        );
        assert_eq!(
            normalize_aws_resource_type("AWS::EKS::Nodegroup"),
            "aws_eks_node_group"
        );
        assert_eq!(normalize_aws_resource_type("aws_iam_role"), "aws_iam_role");

        assert_eq!(
            normalize_gcp_asset_type("storage.googleapis.com/Bucket"),
            "google_storage_bucket"
        );
        assert_eq!(
            normalize_gcp_asset_type("cloudkms.googleapis.com/CryptoKey"),
            "google_kms_crypto_key"
        );
        assert_eq!(
            normalize_gcp_asset_type("iam.googleapis.com/ServiceAccount"),
            "google_service_account"
        );
    }

    #[test]
    fn sanitizes_identifiers_and_escapes_hcl_interpolations() {
        assert_eq!(sanitize_hcl_identifier("123-prod.vpc!"), "r_123_prod_vpc");
        assert_eq!(sanitize_hcl_identifier("---"), "imported_resource");
        assert_eq!(
            escape_hcl_string("a\"b\\c\nd${secret}%{if x}"),
            "a\\\"b\\\\c\\nd$${secret}%%{if x}"
        );
    }

    #[test]
    fn handles_indexed_tfstate_instances_and_clean_zero_diff() {
        let tfstate = r#"{
            "version": 4,
            "resources": [
                {
                    "mode": "managed",
                    "type": "aws_subnet",
                    "name": "private",
                    "instances": [
                        {
                            "index_key": "az-a",
                            "attributes": { "id": "subnet-aaa", "cidr_block": "10.0.1.0/24" }
                        },
                        {
                            "index_key": 1,
                            "attributes": { "id": "subnet-bbb", "cidr_block": "10.0.2.0/24" }
                        }
                    ]
                }
            ]
        }"#;
        let live = vec![
            CloudResourceSnapshot {
                resource_type: "aws_subnet".to_string(),
                resource_id: "subnet-aaa".to_string(),
                suggested_name: None,
                attributes: BTreeMap::from([("cidr_block".to_string(), json!("10.0.1.0/24"))]),
            },
            CloudResourceSnapshot {
                resource_type: "aws_subnet".to_string(),
                resource_id: "subnet-bbb".to_string(),
                suggested_name: None,
                attributes: BTreeMap::from([("cidr_block".to_string(), json!("10.0.2.0/24"))]),
            },
        ];
        let report =
            detect_drift_and_generate_imports(CloudProvider::Aws, &live, Some(tfstate)).unwrap();
        assert!(report.findings.is_empty());
        assert!(report.generated_import_hcl.is_empty());
        assert!(report.zero_diff_ready);
    }
}
