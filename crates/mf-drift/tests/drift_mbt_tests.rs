//! Stateful Model-Based Testing (MBT) suite for `mf-drift`.
//!
//! Covers three independent stateful state machines driven by `proptest` action sequences:
//! 1. Brownfield `Drift` state convergence (`terraform.tfstate` v4 vs live cloud inventory
//!    across AWS, GCP, and Azure) verified against `DriftModelOracle`.
//! 2. Multi-rule CEL policy evaluation & stack catalogue SHA-256/SPDX governance state
//!    machine verified against `PolicyCatalogueOracle`.
//! 3. Air-gapped OCI Image Layout v1.0 / `.tar.gz` bundle export, tamper-injection,
//!    in-memory verification, reload, and Wasmtime execution roundtrip verified against
//!    `OciBundleOracle`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;

use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use mf_drift::{
    assemble_minimal_wasm_byte_scan_module, audit_catalogue_entries, builtin_stack_catalogue,
    catalogue_component_provenance_digest, detect_drift_and_generate_imports, escape_hcl_string,
    evaluate_policies, execute_wasm_check, export_airgapped_oci_bundle,
    import_airgapped_oci_bundle, load_wasm_oci_layout, package_wasm_oci_layout,
    parse_cloud_inventory_json, sanitize_hcl_identifier, verify_catalogue_digests,
    CloudResourceSnapshot, DriftError, OciWasmBundleMetadata, PolicyRule, WasmExtensionManifest,
    ALLOWED_WASM_CAPABILITIES, DEFAULT_WASM_MAX_FUEL, FORBIDDEN_LICENSES, FORBIDDEN_SHIPPED_TOOLS,
};
use mf_protocol::{sha256_hex, CloudProvider, DriftKind, RiskLevel, StackComponentEntry};
use proptest::prelude::*;
use serde_json::{json, Map, Value};
use tempfile::TempDir;

// ===========================================================================
// 1. Brownfield Drift State Convergence MBT (tfstate v4 vs Live Cloud Inventory)
// ===========================================================================

const DRIFT_METADATA_KEYS: &[&str] = &[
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

const DRIFT_READ_ONLY_IMPORT_KEYS: &[&str] = &[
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

#[derive(Debug, Clone)]
enum AttrMutation {
    Tier(u8),
    Encrypted(bool),
    Replicas(u8),
    OwnerTag(u8),
    OptionalNote(Option<u8>),
    MetadataOnly { key_idx: u8, revision: u8 },
}

#[derive(Debug, Clone)]
enum DriftAction {
    CreateCloudResource {
        kind_idx: u8,
        slot: u8,
        tier: u8,
        encrypted: bool,
        replicas: u8,
        env_idx: u8,
    },
    ModifyCloudAttr {
        slot: u8,
        mutation: AttrMutation,
    },
    DeleteCloudResource {
        slot: u8,
    },
    PartialSyncSlotToTfstate {
        slot: u8,
    },
    SyncToTfstate,
    RunDriftScan,
    GenerateImportHcl,
}

#[derive(Debug, Clone)]
struct OracleStateEntry {
    resource_type: String,
    resource_id: String,
    local_name: String,
    address: String,
    attributes: BTreeMap<String, Value>,
}

struct DriftModelOracle {
    provider: CloudProvider,
    /// Slot -> `(resource_type, resource_id)` for deterministic targeting by actions.
    slot_keys: BTreeMap<u8, (String, String)>,
    /// Live cloud inventory keyed by `(resource_type, resource_id)`.
    cloud: BTreeMap<(String, String), CloudResourceSnapshot>,
    /// Managed `terraform.tfstate` v4 state keyed by `(resource_type, resource_id)`.
    tfstate: BTreeMap<(String, String), OracleStateEntry>,
    has_tfstate_file: bool,
}

impl DriftModelOracle {
    fn new(provider: CloudProvider) -> Self {
        Self {
            provider,
            slot_keys: BTreeMap::new(),
            cloud: BTreeMap::new(),
            tfstate: BTreeMap::new(),
            has_tfstate_file: false,
        }
    }

    fn resource_type_for(&self, kind_idx: u8) -> &'static str {
        match self.provider {
            CloudProvider::Aws => match kind_idx % 4 {
                0 => "aws_s3_bucket",
                1 => "aws_vpc",
                2 => "aws_db_instance",
                _ => "aws_subnet",
            },
            CloudProvider::Gcp => match kind_idx % 4 {
                0 => "google_storage_bucket",
                1 => "google_compute_network",
                2 => "google_sql_database_instance",
                _ => "google_service_account",
            },
            CloudProvider::Azure => match kind_idx % 4 {
                0 => "azurerm_storage_account",
                1 => "azurerm_virtual_network",
                2 => "azurerm_key_vault",
                _ => "azurerm_kubernetes_cluster",
            },
        }
    }

    fn resource_id_for(&self, resource_type: &str, slot: u8) -> String {
        match self.provider {
            CloudProvider::Aws => format!("aws-{resource_type}-{slot:02}"),
            CloudProvider::Gcp => format!("projects/acme-prod/global/{resource_type}/res-{slot:02}"),
            CloudProvider::Azure => format!(
                "/subscriptions/00000000-0000-0000-0000-000000000001/resourceGroups/rg-prod/providers/Microsoft.Compute/{resource_type}/res-{slot:02}"
            ),
        }
    }

    fn tier_name(tier: u8) -> &'static str {
        match tier % 3 {
            0 => "standard",
            1 => "premium",
            _ => "archive",
        }
    }

    fn env_name(env_idx: u8) -> &'static str {
        match env_idx % 3 {
            0 => "dev",
            1 => "staging",
            _ => "prod",
        }
    }

    fn owner_name(idx: u8) -> &'static str {
        match idx % 3 {
            0 => "platform",
            1 => "payments",
            _ => "security",
        }
    }

    fn create_cloud_resource(
        &mut self,
        kind_idx: u8,
        slot: u8,
        tier: u8,
        encrypted: bool,
        replicas: u8,
        env_idx: u8,
    ) {
        let slot = slot % 6;
        let (resource_type, resource_id) = if let Some(existing) = self.slot_keys.get(&slot) {
            existing.clone()
        } else {
            let rtype = self.resource_type_for(kind_idx).to_string();
            let rid = self.resource_id_for(&rtype, slot);
            self.slot_keys.insert(slot, (rtype.clone(), rid.clone()));
            (rtype, rid)
        };

        let mut attributes = BTreeMap::new();
        attributes.insert("tier".to_string(), json!(Self::tier_name(tier)));
        attributes.insert("encrypted".to_string(), json!(encrypted));
        attributes.insert("replicas".to_string(), json!(u64::from((replicas % 5) + 1)));
        attributes.insert(
            "tags".to_string(),
            json!({
                "env": Self::env_name(env_idx),
                "owner": "platform",
            }),
        );
        // Include a read-only metadata key to ensure it is ignored by drift & import HCL.
        attributes.insert("etag".to_string(), json!(format!("etag-init-{slot}")));

        let snap = CloudResourceSnapshot {
            resource_type: resource_type.clone(),
            resource_id: resource_id.clone(),
            suggested_name: Some(format!("svc-{slot}-${{env}}")),
            attributes,
        };
        self.cloud.insert((resource_type, resource_id), snap);
    }

    fn modify_cloud_attr(&mut self, slot: u8, mutation: &AttrMutation) {
        let slot = slot % 6;
        let Some(key) = self.slot_keys.get(&slot).cloned() else {
            return;
        };
        let Some(snap) = self.cloud.get_mut(&key) else {
            return;
        };

        match mutation {
            AttrMutation::Tier(t) => {
                snap.attributes
                    .insert("tier".to_string(), json!(Self::tier_name(*t)));
            }
            AttrMutation::Encrypted(enc) => {
                snap.attributes.insert("encrypted".to_string(), json!(*enc));
            }
            AttrMutation::Replicas(r) => {
                snap.attributes
                    .insert("replicas".to_string(), json!(u64::from((*r % 5) + 1)));
            }
            AttrMutation::OwnerTag(owner) => {
                let mut tags = snap
                    .attributes
                    .get("tags")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                tags.insert("owner".to_string(), json!(Self::owner_name(*owner)));
                snap.attributes
                    .insert("tags".to_string(), Value::Object(tags));
            }
            AttrMutation::OptionalNote(note_opt) => match note_opt {
                Some(n) => {
                    snap.attributes
                        .insert("note".to_string(), json!(format!("note-{n}")));
                }
                None => {
                    snap.attributes.insert("note".to_string(), Value::Null);
                }
            },
            AttrMutation::MetadataOnly { key_idx, revision } => {
                let meta_key = match key_idx % 4 {
                    0 => "etag",
                    1 => "last_modified",
                    2 => "arn",
                    _ => "provisioning_state",
                };
                snap.attributes
                    .insert(meta_key.to_string(), json!(format!("meta-rev-{revision}")));
            }
        }
    }

    fn delete_cloud_resource(&mut self, slot: u8) {
        let slot = slot % 6;
        if let Some(key) = self.slot_keys.get(&slot).cloned() {
            self.cloud.remove(&key);
        }
    }

    fn partial_sync_slot_to_tfstate(&mut self, slot: u8) {
        let slot = slot % 6;
        let Some(key) = self.slot_keys.get(&slot).cloned() else {
            return;
        };
        self.has_tfstate_file = true;
        if let Some(snap) = self.cloud.get(&key) {
            let local_name = format!("managed_slot_{slot}");
            let address = format!("{}.{local_name}", snap.resource_type);
            let mut attrs = snap.attributes.clone();
            attrs.insert("id".to_string(), json!(snap.resource_id));
            self.tfstate.insert(
                key,
                OracleStateEntry {
                    resource_type: snap.resource_type.clone(),
                    resource_id: snap.resource_id.clone(),
                    local_name,
                    address,
                    attributes: attrs,
                },
            );
        } else {
            self.tfstate.remove(&key);
        }
    }

    fn sync_all_to_tfstate(&mut self) {
        self.has_tfstate_file = true;
        self.tfstate.clear();
        for (idx, (key, snap)) in self.cloud.iter().enumerate() {
            let local_name = format!("synced_{idx}");
            let address = format!("{}.{local_name}", snap.resource_type);
            let mut attrs = snap.attributes.clone();
            attrs.insert("id".to_string(), json!(snap.resource_id));
            self.tfstate.insert(
                key.clone(),
                OracleStateEntry {
                    resource_type: snap.resource_type.clone(),
                    resource_id: snap.resource_id.clone(),
                    local_name,
                    address,
                    attributes: attrs,
                },
            );
        }
    }

    fn live_snapshots(&self) -> Vec<CloudResourceSnapshot> {
        self.cloud.values().cloned().collect()
    }

    fn render_tfstate_v4(&self) -> Option<String> {
        if !self.has_tfstate_file {
            return None;
        }
        let resources: Vec<Value> = self
            .tfstate
            .values()
            .map(|entry| {
                let mut attr_map = Map::new();
                for (k, v) in &entry.attributes {
                    attr_map.insert(k.clone(), v.clone());
                }
                attr_map.insert("id".to_string(), Value::String(entry.resource_id.clone()));
                json!({
                    "mode": "managed",
                    "type": entry.resource_type,
                    "name": entry.local_name,
                    "instances": [
                        {
                            "attributes": Value::Object(attr_map)
                        }
                    ]
                })
            })
            .collect();

        Some(
            json!({
                "version": 4,
                "terraform_version": "1.8.8",
                "serial": 1,
                "resources": resources
            })
            .to_string(),
        )
    }

    fn expected_changed_attrs(
        live: &BTreeMap<String, Value>,
        state: &BTreeMap<String, Value>,
    ) -> Vec<String> {
        let mut changed = BTreeSet::new();
        for (k, live_v) in live {
            if DRIFT_METADATA_KEYS.contains(&k.as_str()) {
                continue;
            }
            match state.get(k) {
                Some(state_v) => {
                    if live_v != state_v {
                        changed.insert(k.clone());
                    }
                }
                None => {
                    if !live_v.is_null() {
                        changed.insert(k.clone());
                    }
                }
            }
        }
        changed.into_iter().collect()
    }

    fn expected_findings(&self) -> BTreeMap<(String, String), (DriftKind, Vec<String>)> {
        let mut expected = BTreeMap::new();
        for (key, snap) in &self.cloud {
            if let Some(state_entry) = self.tfstate.get(key) {
                let changed =
                    Self::expected_changed_attrs(&snap.attributes, &state_entry.attributes);
                if !changed.is_empty() {
                    expected.insert(key.clone(), (DriftKind::ModifiedInCloud, changed));
                }
            } else {
                expected.insert(key.clone(), (DriftKind::UnmanagedInCloud, Vec::new()));
            }
        }
        for key in self.tfstate.keys() {
            if !self.cloud.contains_key(key) {
                expected.insert(key.clone(), (DriftKind::MissingFromCloud, Vec::new()));
            }
        }
        expected
    }
}

fn arb_cloud_provider() -> impl Strategy<Value = CloudProvider> {
    prop_oneof![
        Just(CloudProvider::Aws),
        Just(CloudProvider::Gcp),
        Just(CloudProvider::Azure),
    ]
}

fn arb_attr_mutation() -> impl Strategy<Value = AttrMutation> {
    prop_oneof![
        any::<u8>().prop_map(AttrMutation::Tier),
        any::<bool>().prop_map(AttrMutation::Encrypted),
        any::<u8>().prop_map(AttrMutation::Replicas),
        any::<u8>().prop_map(AttrMutation::OwnerTag),
        prop::option::of(any::<u8>()).prop_map(AttrMutation::OptionalNote),
        (any::<u8>(), any::<u8>())
            .prop_map(|(key_idx, revision)| AttrMutation::MetadataOnly { key_idx, revision }),
    ]
}

fn arb_drift_action() -> impl Strategy<Value = DriftAction> {
    prop_oneof![
        4 => (any::<u8>(), any::<u8>(), any::<u8>(), any::<bool>(), any::<u8>(), any::<u8>()).prop_map(
            |(kind_idx, slot, tier, encrypted, replicas, env_idx)| DriftAction::CreateCloudResource {
                kind_idx,
                slot,
                tier,
                encrypted,
                replicas,
                env_idx,
            },
        ),
        4 => (any::<u8>(), arb_attr_mutation())
            .prop_map(|(slot, mutation)| DriftAction::ModifyCloudAttr { slot, mutation }),
        2 => any::<u8>().prop_map(|slot| DriftAction::DeleteCloudResource { slot }),
        2 => any::<u8>().prop_map(|slot| DriftAction::PartialSyncSlotToTfstate { slot }),
        2 => Just(DriftAction::SyncToTfstate),
        3 => Just(DriftAction::RunDriftScan),
        2 => Just(DriftAction::GenerateImportHcl),
    ]
}

fn assert_balanced_braces(hcl: &str) -> Result<(), String> {
    let mut depth: i32 = 0;
    let mut in_string = false;
    let mut escaped = false;
    for ch in hcl.chars() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth < 0 {
                    return Err("unbalanced closing brace `}` in generated HCL".to_string());
                }
            }
            _ => {}
        }
    }
    if in_string {
        return Err("unterminated string literal in generated HCL".to_string());
    }
    if depth != 0 {
        return Err(format!(
            "unbalanced braces in generated HCL (depth={depth})"
        ));
    }
    Ok(())
}

fn verify_drift_scan_against_oracle(
    oracle: &DriftModelOracle,
    check_hcl_details: bool,
) -> Result<(), TestCaseError> {
    let live = oracle.live_snapshots();
    let tfstate_json = oracle.render_tfstate_v4();
    let report = detect_drift_and_generate_imports(oracle.provider, &live, tfstate_json.as_deref())
        .expect("drift scan must succeed on valid snapshots and tfstate v4");

    prop_assert_eq!(report.provider, oracle.provider);
    prop_assert_eq!(report.scanned_resources, live.len());

    let expected = oracle.expected_findings();
    prop_assert_eq!(
        report.findings.len(),
        expected.len(),
        "finding count mismatch: actual={:?}, expected={:?}",
        report.findings,
        expected
    );

    let mut seen_keys = BTreeSet::new();
    let mut unmanaged_findings = Vec::new();
    for finding in &report.findings {
        let key = (finding.resource_type.clone(), finding.resource_id.clone());
        prop_assert!(
            seen_keys.insert(key.clone()),
            "duplicate finding for {:?}",
            key
        );
        let (exp_kind, exp_changed) = expected
            .get(&key)
            .expect("finding key must exist in oracle expectations");
        prop_assert_eq!(finding.kind, *exp_kind, "drift kind mismatch for {:?}", key);
        prop_assert_eq!(
            &finding.changed_attributes,
            exp_changed,
            "changed_attributes mismatch for {:?}",
            key
        );

        match finding.kind {
            DriftKind::UnmanagedInCloud => {
                unmanaged_findings.push(finding);
            }
            DriftKind::ModifiedInCloud | DriftKind::MissingFromCloud => {
                let state_entry = oracle
                    .tfstate
                    .get(&key)
                    .expect("modified/missing finding must exist in tfstate");
                prop_assert_eq!(&finding.address, &state_entry.address);
            }
        }
    }

    let expected_zero_diff_ready = expected
        .values()
        .all(|(kind, _)| *kind == DriftKind::UnmanagedInCloud);
    prop_assert_eq!(report.zero_diff_ready, expected_zero_diff_ready);

    if check_hcl_details {
        if unmanaged_findings.is_empty() {
            prop_assert!(report.generated_import_hcl.is_empty());
        } else {
            prop_assert!(
                assert_balanced_braces(&report.generated_import_hcl).is_ok(),
                "generated HCL had unbalanced braces:\n{}",
                report.generated_import_hcl
            );
            let import_block_count = report.generated_import_hcl.matches("import {\n").count();
            let resource_block_count = report.generated_import_hcl.matches("\nresource \"").count()
                + usize::from(report.generated_import_hcl.starts_with("resource \""));
            prop_assert_eq!(import_block_count, unmanaged_findings.len());
            prop_assert_eq!(resource_block_count, unmanaged_findings.len());

            let mut unique_addresses = BTreeSet::new();
            for finding in &unmanaged_findings {
                prop_assert!(
                    unique_addresses.insert(finding.address.clone()),
                    "duplicate generated import address `{}`",
                    finding.address
                );
                let (rtype, local_name) = finding
                    .address
                    .split_once('.')
                    .expect("address must be <resource_type>.<local_name>");
                prop_assert_eq!(rtype, finding.resource_type.as_str());
                prop_assert_eq!(sanitize_hcl_identifier(local_name), local_name);

                let expected_to = format!("  to = {}\n", finding.address);
                let expected_id =
                    format!("  id = \"{}\"\n", escape_hcl_string(&finding.resource_id));
                let expected_res_header = format!("resource \"{rtype}\" \"{local_name}\" {{\n");
                prop_assert!(
                    report.generated_import_hcl.contains(&expected_to),
                    "missing `{expected_to}` in HCL"
                );
                prop_assert!(
                    report.generated_import_hcl.contains(&expected_id),
                    "missing `{expected_id}` in HCL"
                );
                prop_assert!(
                    report.generated_import_hcl.contains(&expected_res_header),
                    "missing `{expected_res_header}` in HCL"
                );
            }

            // Read-only provider attributes must never be emitted inside generated `resource` blocks.
            for chunk in report.generated_import_hcl.split("\nresource \"").skip(1) {
                let resource_body = chunk.split("\nimport {").next().unwrap_or(chunk);
                for ro_key in DRIFT_READ_ONLY_IMPORT_KEYS {
                    let forbidden_assignment = format!("\n  {ro_key} = ");
                    prop_assert!(
                        !resource_body.contains(&forbidden_assignment),
                        "read-only attribute `{ro_key}` leaked into generated resource HCL:\n{resource_body}"
                    );
                }
            }
        }
    }

    Ok(())
}

// ===========================================================================
// 2. Multi-Rule CEL Policy & Catalogue Verification State Machine
// ===========================================================================

#[derive(Debug, Clone)]
enum RuleTemplate {
    MaxRiskScore(i64),
    MaxBlastRadius(i64),
    ForbidDestructiveSql,
    ProdRequiresSecopsApproval(usize),
    ShortCircuitRiskRatio(i64),
    HasCustomOverrideOrRiskCap(i64),
    AllowedCloudsAwsGcp,
    AllApprovalsLowercaseAlpha,
}

#[derive(Debug, Clone)]
struct ModelPolicyRule {
    id: String,
    description: String,
    template: RuleTemplate,
    severity: RiskLevel,
}

impl ModelPolicyRule {
    fn to_cel_rule(&self) -> PolicyRule {
        let expression = match &self.template {
            RuleTemplate::MaxRiskScore(limit) => format!("risk_score <= {limit}"),
            RuleTemplate::MaxBlastRadius(limit) => format!("blast_radius <= {limit}"),
            RuleTemplate::ForbidDestructiveSql => {
                "!sql_hazards.exists(h, h.startsWith(\"DROP\") || h == \"TRUNCATE\")".to_string()
            }
            RuleTemplate::ProdRequiresSecopsApproval(min_count) => format!(
                "env != \"prod\" || (\"secops\" in approvals && approvals.size() >= {min_count})"
            ),
            RuleTemplate::ShortCircuitRiskRatio(max_ratio) => {
                format!("blast_radius == 0 || (risk_score / blast_radius) <= {max_ratio}")
            }
            RuleTemplate::HasCustomOverrideOrRiskCap(cap) => format!(
                "(has(custom.override_limit) && custom.override_limit >= 5) ? true : risk_score <= {cap}"
            ),
            RuleTemplate::AllowedCloudsAwsGcp => "cloud in [\"aws\", \"gcp\"]".to_string(),
            RuleTemplate::AllApprovalsLowercaseAlpha => {
                "approvals.all(a, a.matches(\"^[a-z]+$\"))".to_string()
            }
        };
        PolicyRule {
            id: self.id.clone(),
            description: self.description.clone(),
            expression,
            severity: self.severity,
        }
    }

    fn eval_oracle(&self, ctx: &PolicyContext) -> bool {
        match &self.template {
            RuleTemplate::MaxRiskScore(limit) => ctx.risk_score <= *limit,
            RuleTemplate::MaxBlastRadius(limit) => ctx.blast_radius <= *limit,
            RuleTemplate::ForbidDestructiveSql => !ctx
                .sql_hazards
                .iter()
                .any(|h| h.starts_with("DROP") || h == "TRUNCATE"),
            RuleTemplate::ProdRequiresSecopsApproval(min_count) => {
                ctx.env != "prod"
                    || (ctx.approvals.iter().any(|a| a == "secops")
                        && ctx.approvals.len() >= *min_count)
            }
            RuleTemplate::ShortCircuitRiskRatio(max_ratio) => {
                ctx.blast_radius == 0 || (ctx.risk_score / ctx.blast_radius) <= *max_ratio
            }
            RuleTemplate::HasCustomOverrideOrRiskCap(cap) => {
                if let Some(&v) = ctx.custom_attrs.get("override_limit") {
                    if v >= 5 {
                        return true;
                    }
                }
                ctx.risk_score <= *cap
            }
            RuleTemplate::AllowedCloudsAwsGcp => ctx.cloud == "aws" || ctx.cloud == "gcp",
            RuleTemplate::AllApprovalsLowercaseAlpha => ctx
                .approvals
                .iter()
                .all(|a| !a.is_empty() && a.bytes().all(|b| b.is_ascii_lowercase())),
        }
    }
}

#[derive(Debug, Clone)]
struct PolicyContext {
    risk_score: i64,
    blast_radius: i64,
    sql_hazards: Vec<String>,
    approvals: Vec<String>,
    env: String,
    cloud: String,
    custom_attrs: BTreeMap<String, i64>,
}

impl PolicyContext {
    fn default_clean() -> Self {
        Self {
            risk_score: 20,
            blast_radius: 2,
            sql_hazards: vec!["CREATE INDEX".to_string()],
            approvals: vec!["secops".to_string(), "sre".to_string()],
            env: "staging".to_string(),
            cloud: "aws".to_string(),
            custom_attrs: BTreeMap::new(),
        }
    }

    fn to_json(&self) -> Value {
        let mut custom = Map::new();
        for (k, v) in &self.custom_attrs {
            custom.insert(k.clone(), json!(v));
        }
        json!({
            "risk_score": self.risk_score,
            "blast_radius": self.blast_radius,
            "sql_hazards": self.sql_hazards,
            "approvals": self.approvals,
            "env": self.env,
            "cloud": self.cloud,
            "custom": Value::Object(custom),
        })
    }
}

#[derive(Debug, Clone)]
enum LicenseChoice {
    Permissive(u8),
    Forbidden(u8),
    CompoundForbidden,
    Empty,
}

#[derive(Debug, Clone)]
enum DigestChoice {
    ValidProvenance,
    SyntheticSequential,
    UppercaseHex,
    MutableTag,
    DuplicateFirst,
}

#[derive(Debug, Clone)]
enum CatalogueTamper {
    CorruptDigestByte,
    SetSyntheticDigest,
    SetForbiddenLicense(u8),
    SetForbiddenTool(u8),
    DuplicateDigest,
}

#[derive(Debug, Clone)]
enum PolicyCatalogueAction {
    AddPolicyRule {
        template: RuleTemplate,
        severity: RiskLevel,
    },
    RemovePolicyRule {
        idx: u8,
    },
    UpdateContext {
        risk_score: i64,
        blast_radius: i64,
        hazard_mask: u8,
        approval_mask: u8,
        env_idx: u8,
        cloud_idx: u8,
        override_limit: Option<i64>,
    },
    EvaluatePolicies,
    AddCatalogueComponent {
        name_idx: u8,
        license: LicenseChoice,
        digest: DigestChoice,
    },
    TamperCatalogueEntry {
        idx: u8,
        tamper: CatalogueTamper,
    },
    RepairCatalogue,
    AuditCatalogue,
}

struct PolicyCatalogueOracle {
    rules: Vec<ModelPolicyRule>,
    next_rule_seq: usize,
    ctx: PolicyContext,
    catalogue: Vec<StackComponentEntry>,
    next_comp_seq: usize,
}

impl PolicyCatalogueOracle {
    fn new() -> Self {
        Self {
            rules: Vec::new(),
            next_rule_seq: 1,
            ctx: PolicyContext::default_clean(),
            catalogue: builtin_stack_catalogue(),
            next_comp_seq: 1,
        }
    }

    fn add_rule(&mut self, template: RuleTemplate, severity: RiskLevel) {
        let id = format!("rule-{}", self.next_rule_seq);
        self.next_rule_seq += 1;
        self.rules.push(ModelPolicyRule {
            description: format!("MBT policy invariant {id}"),
            id,
            template,
            severity,
        });
    }

    fn remove_rule(&mut self, idx: u8) {
        if !self.rules.is_empty() {
            let pos = (idx as usize) % self.rules.len();
            self.rules.remove(pos);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn update_context(
        &mut self,
        risk_score: i64,
        blast_radius: i64,
        hazard_mask: u8,
        approval_mask: u8,
        env_idx: u8,
        cloud_idx: u8,
        override_limit: Option<i64>,
    ) {
        self.ctx.risk_score = risk_score;
        self.ctx.blast_radius = blast_radius;

        let mut hazards = Vec::new();
        if (hazard_mask & 1) != 0 {
            hazards.push("DROP TABLE users".to_string());
        }
        if (hazard_mask & 2) != 0 {
            hazards.push("TRUNCATE".to_string());
        }
        if (hazard_mask & 4) != 0 {
            hazards.push("CREATE INDEX".to_string());
        }
        self.ctx.sql_hazards = hazards;

        let mut approvals = Vec::new();
        if (approval_mask & 1) != 0 {
            approvals.push("secops".to_string());
        }
        if (approval_mask & 2) != 0 {
            approvals.push("dba".to_string());
        }
        if (approval_mask & 4) != 0 {
            approvals.push("sre".to_string());
        }
        if (approval_mask & 8) != 0 {
            approvals.push("Bot-123".to_string());
        }
        self.ctx.approvals = approvals;

        self.ctx.env = match env_idx % 3 {
            0 => "dev",
            1 => "staging",
            _ => "prod",
        }
        .to_string();

        self.ctx.cloud = match cloud_idx % 3 {
            0 => "aws",
            1 => "gcp",
            _ => "azure",
        }
        .to_string();

        self.ctx.custom_attrs.clear();
        if let Some(lim) = override_limit {
            self.ctx
                .custom_attrs
                .insert("override_limit".to_string(), lim);
        }
    }

    fn add_catalogue_component(
        &mut self,
        name_idx: u8,
        license: &LicenseChoice,
        digest: &DigestChoice,
    ) {
        let seq = self.next_comp_seq;
        self.next_comp_seq += 1;

        let name = match name_idx % 5 {
            0 => format!("open-proxy-{seq}"),
            1 => format!("metrics-collector-{seq}"),
            2 => format!("mesh-router-{seq}"),
            3 => "terraform".to_string(),
            _ => format!("policy-sidecar-{seq}"),
        };
        let layer = format!("custom_layer_{}", seq % 4);
        let version = format!("1.{seq}.0");
        let spdx_license = match license {
            LicenseChoice::Permissive(0) => "Apache-2.0".to_string(),
            LicenseChoice::Permissive(1) => "MIT".to_string(),
            LicenseChoice::Permissive(_) => "BSD-3-Clause".to_string(),
            LicenseChoice::Forbidden(i) => {
                FORBIDDEN_LICENSES[(*i as usize) % FORBIDDEN_LICENSES.len()].to_string()
            }
            LicenseChoice::CompoundForbidden => "MIT OR BUSL-1.1".to_string(),
            LicenseChoice::Empty => "   ".to_string(),
        };
        let repo = format!("ghcr.io/makefast/{name}");
        let valid_digest =
            catalogue_component_provenance_digest(&layer, &name, &version, &spdx_license, &repo);
        let oci_digest = match digest {
            DigestChoice::ValidProvenance => valid_digest,
            DigestChoice::SyntheticSequential => {
                format!("sha256:{}", "0123456789abcdef".repeat(4))
            }
            DigestChoice::UppercaseHex => valid_digest.to_ascii_uppercase(),
            DigestChoice::MutableTag => "latest".to_string(),
            DigestChoice::DuplicateFirst => self
                .catalogue
                .first()
                .map(|e| e.oci_digest.clone())
                .unwrap_or(valid_digest),
        };

        self.catalogue.push(StackComponentEntry {
            layer,
            name,
            version,
            spdx_license,
            oci_digest,
            replaces: vec!["LegacyTool".to_string()],
        });
    }

    fn tamper_catalogue_entry(&mut self, idx: u8, tamper: &CatalogueTamper) {
        if self.catalogue.is_empty() {
            return;
        }
        let pos = (idx as usize) % self.catalogue.len();
        match tamper {
            CatalogueTamper::CorruptDigestByte => {
                // Truncate digest to invalid length.
                self.catalogue[pos].oci_digest = "sha256:deadbeef".to_string();
            }
            CatalogueTamper::SetSyntheticDigest => {
                self.catalogue[pos].oci_digest = format!("sha256:{}", "a1b2c3d4".repeat(8));
            }
            CatalogueTamper::SetForbiddenLicense(i) => {
                let lic = FORBIDDEN_LICENSES[(*i as usize) % FORBIDDEN_LICENSES.len()];
                self.catalogue[pos].spdx_license = lic.to_string();
            }
            CatalogueTamper::SetForbiddenTool(i) => {
                let tool = FORBIDDEN_SHIPPED_TOOLS[(*i as usize) % FORBIDDEN_SHIPPED_TOOLS.len()];
                self.catalogue[pos].name = format!("HashiCorp {tool}");
            }
            CatalogueTamper::DuplicateDigest => {
                if self.catalogue.len() >= 2 {
                    let other = (pos + 1) % self.catalogue.len();
                    self.catalogue[pos].oci_digest = self.catalogue[other].oci_digest.clone();
                } else {
                    self.catalogue[pos].oci_digest = "sha256:short".to_string();
                }
            }
        }
    }

    fn repair_catalogue(&mut self) {
        self.catalogue = builtin_stack_catalogue();
    }

    fn expected_digests_valid(&self) -> bool {
        let mut seen = BTreeSet::new();
        for entry in &self.catalogue {
            let Some(hex) = entry.oci_digest.strip_prefix("sha256:") else {
                return false;
            };
            if hex.len() != 64
                || !hex
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return false;
            }
            if hex.contains("01234567")
                || hex.contains("a1b2c3d4a1b2c3d4")
                || hex.contains("deadbeef")
            {
                return false;
            }
            if !seen.insert(entry.oci_digest.as_str()) {
                return false;
            }
        }
        true
    }

    fn expected_catalogue_audit_ok(&self) -> bool {
        if !self.expected_digests_valid() {
            return false;
        }
        for entry in &self.catalogue {
            let name = entry.name.trim();
            if name.is_empty() || entry.layer.trim().is_empty() || entry.version.trim().is_empty() {
                return false;
            }
            let name_lower = name.to_ascii_lowercase();
            for &tool in FORBIDDEN_SHIPPED_TOOLS {
                if name_lower == tool
                    || name_lower
                        .split(|c: char| !c.is_ascii_alphanumeric())
                        .any(|tok| tok == tool)
                {
                    return false;
                }
            }
            let spdx = entry.spdx_license.trim();
            if spdx.is_empty() {
                return false;
            }
            for &lic in FORBIDDEN_LICENSES {
                if spdx
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '.')
                    .any(|tok| tok.eq_ignore_ascii_case(lic))
                {
                    return false;
                }
            }
        }
        true
    }
}

fn arb_risk_level() -> impl Strategy<Value = RiskLevel> {
    prop_oneof![
        Just(RiskLevel::Low),
        Just(RiskLevel::Medium),
        Just(RiskLevel::High),
        Just(RiskLevel::Critical),
    ]
}

fn arb_rule_template() -> impl Strategy<Value = RuleTemplate> {
    prop_oneof![
        (0i64..=100i64).prop_map(RuleTemplate::MaxRiskScore),
        (0i64..=30i64).prop_map(RuleTemplate::MaxBlastRadius),
        Just(RuleTemplate::ForbidDestructiveSql),
        (1usize..=3usize).prop_map(RuleTemplate::ProdRequiresSecopsApproval),
        (5i64..=40i64).prop_map(RuleTemplate::ShortCircuitRiskRatio),
        (10i64..=80i64).prop_map(RuleTemplate::HasCustomOverrideOrRiskCap),
        Just(RuleTemplate::AllowedCloudsAwsGcp),
        Just(RuleTemplate::AllApprovalsLowercaseAlpha),
    ]
}

fn arb_policy_catalogue_action() -> impl Strategy<Value = PolicyCatalogueAction> {
    prop_oneof![
        3 => (arb_rule_template(), arb_risk_level())
            .prop_map(|(template, severity)| PolicyCatalogueAction::AddPolicyRule { template, severity }),
        1 => any::<u8>().prop_map(|idx| PolicyCatalogueAction::RemovePolicyRule { idx }),
        3 => (
            0i64..=100i64,
            0i64..=20i64,
            any::<u8>(),
            any::<u8>(),
            any::<u8>(),
            any::<u8>(),
            prop::option::of(0i64..=10i64),
        )
            .prop_map(
                |(risk_score, blast_radius, hazard_mask, approval_mask, env_idx, cloud_idx, override_limit)| {
                    PolicyCatalogueAction::UpdateContext {
                        risk_score,
                        blast_radius,
                        hazard_mask,
                        approval_mask,
                        env_idx,
                        cloud_idx,
                        override_limit,
                    }
                },
            ),
        3 => Just(PolicyCatalogueAction::EvaluatePolicies),
        2 => (
            any::<u8>(),
            prop_oneof![
                3 => any::<u8>().prop_map(LicenseChoice::Permissive),
                1 => any::<u8>().prop_map(LicenseChoice::Forbidden),
                1 => Just(LicenseChoice::CompoundForbidden),
                1 => Just(LicenseChoice::Empty),
            ],
            prop_oneof![
                3 => Just(DigestChoice::ValidProvenance),
                1 => Just(DigestChoice::SyntheticSequential),
                1 => Just(DigestChoice::UppercaseHex),
                1 => Just(DigestChoice::MutableTag),
                1 => Just(DigestChoice::DuplicateFirst),
            ],
        )
            .prop_map(|(name_idx, license, digest)| {
                PolicyCatalogueAction::AddCatalogueComponent {
                    name_idx,
                    license,
                    digest,
                }
            }),
        2 => (
            any::<u8>(),
            prop_oneof![
                Just(CatalogueTamper::CorruptDigestByte),
                Just(CatalogueTamper::SetSyntheticDigest),
                any::<u8>().prop_map(CatalogueTamper::SetForbiddenLicense),
                any::<u8>().prop_map(CatalogueTamper::SetForbiddenTool),
                Just(CatalogueTamper::DuplicateDigest),
            ],
        )
            .prop_map(|(idx, tamper)| PolicyCatalogueAction::TamperCatalogueEntry { idx, tamper }),
        2 => Just(PolicyCatalogueAction::RepairCatalogue),
        3 => Just(PolicyCatalogueAction::AuditCatalogue),
    ]
}

// ===========================================================================
// 3. Air-Gapped OCI Bundle Export/Import Roundtrip State Machine
// ===========================================================================

#[derive(Debug, Clone)]
enum LayoutTamperTarget {
    WasmLayerBlob,
    ConfigBlob,
    ManifestBlob,
    OciLayoutVersion,
}

#[derive(Debug, Clone)]
enum ArchiveTamperKind {
    CorruptGzipTail,
    TamperWasmLayerInTar,
    CorruptTarHeaderChecksum,
    InjectPathTraversalEntry,
    InjectSymlinkEntry,
}

#[derive(Debug, Clone)]
enum OciBundleAction {
    CreateArtifact {
        slot: u8,
        pattern: String,
        cap_mask: u8,
    },
    PackageOciLayout {
        slot: u8,
    },
    ExportAirgappedBundle {
        slot: u8,
    },
    ImportAndVerifyBundle {
        slot: u8,
        probe_has_pattern: bool,
    },
    TamperOciLayout {
        slot: u8,
        target: LayoutTamperTarget,
    },
    TamperAirgappedArchive {
        slot: u8,
        tamper: ArchiveTamperKind,
    },
    ReExportCleanBundle {
        slot: u8,
    },
}

#[derive(Debug, Clone)]
struct OciArtifactRecord {
    pattern: Vec<u8>,
    manifest: WasmExtensionManifest,
    wasm_bytes: Vec<u8>,
    expected_wasm_sha256: String,
    layout_dir: Option<PathBuf>,
    layout_meta: Option<OciWasmBundleMetadata>,
    layout_tampered: bool,
    archive_path: Option<PathBuf>,
    archive_meta: Option<OciWasmBundleMetadata>,
    archive_tampered: bool,
}

struct OciBundleOracle {
    root: TempDir,
    artifacts: BTreeMap<u8, OciArtifactRecord>,
    step_counter: usize,
}

impl OciBundleOracle {
    fn new() -> Self {
        Self {
            root: TempDir::new().expect("create temp dir for OCI MBT"),
            artifacts: BTreeMap::new(),
            step_counter: 0,
        }
    }

    fn next_dir(&mut self, label: &str) -> PathBuf {
        self.step_counter += 1;
        self.root
            .path()
            .join(format!("{label}-{}", self.step_counter))
    }

    fn create_artifact(&mut self, slot: u8, pattern: &str, cap_mask: u8) {
        let slot = slot % 4;
        let pat_bytes = pattern.as_bytes().to_vec();
        let wasm_bytes = assemble_minimal_wasm_byte_scan_module(&pat_bytes);
        let digest = sha256_hex(&wasm_bytes);

        let mut capabilities = Vec::new();
        for (bit, cap) in ALLOWED_WASM_CAPABILITIES.iter().take(4).enumerate() {
            if (cap_mask & (1 << bit)) != 0 {
                capabilities.push((*cap).to_string());
            }
        }
        if capabilities.is_empty() {
            capabilities.push("read_proof_bundle".to_string());
        }

        let name = format!("mbt-check-slot-{slot}");
        let manifest = WasmExtensionManifest {
            name: name.clone(),
            oci_ref: format!("ghcr.io/makefast/mbt/{name}@sha256:{digest}"),
            wasm_sha256: format!("sha256:{digest}"),
            capabilities,
        };

        self.artifacts.insert(
            slot,
            OciArtifactRecord {
                pattern: pat_bytes,
                manifest,
                wasm_bytes,
                expected_wasm_sha256: digest,
                layout_dir: None,
                layout_meta: None,
                layout_tampered: false,
                archive_path: None,
                archive_meta: None,
                archive_tampered: false,
            },
        );
    }
}

fn build_ustar_header(rel_path: &str, size: usize, typeflag: u8) -> [u8; 512] {
    let mut header = [0u8; 512];
    let path_bytes = rel_path.as_bytes();
    let copy_len = path_bytes.len().min(100);
    header[..copy_len].copy_from_slice(&path_bytes[..copy_len]);

    let write_oct = |slot: &mut [u8], val: u64, digits: usize| {
        let formatted = format!("{val:0width$o}", width = digits);
        let bytes = formatted.as_bytes();
        slot[..digits].copy_from_slice(&bytes[bytes.len() - digits..]);
        if slot.len() > digits {
            slot[digits] = 0;
        }
    };

    write_oct(&mut header[100..108], 0o644, 7);
    write_oct(&mut header[108..116], 0, 7);
    write_oct(&mut header[116..124], 0, 7);
    write_oct(&mut header[124..136], size as u64, 11);
    write_oct(&mut header[136..148], 0, 11);
    header[148..156].fill(b' ');
    header[156] = typeflag;
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");

    let checksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    write_oct(&mut header[148..155], u64::from(checksum), 6);
    header[155] = b' ';
    header
}

fn gunzip_file(path: &std::path::Path) -> Vec<u8> {
    let raw = fs::read(path).expect("read .tar.gz");
    let mut dec = GzDecoder::new(raw.as_slice());
    let mut tar = Vec::new();
    dec.read_to_end(&mut tar).expect("gunzip .tar.gz");
    tar
}

fn re_gzip_file(path: &std::path::Path, tar_bytes: &[u8]) {
    let file = fs::File::create(path).expect("recreate .tar.gz");
    let mut gz = GzEncoder::new(file, Compression::default());
    gz.write_all(tar_bytes).expect("write tar stream");
    gz.finish().expect("finish gzip stream");
}

fn apply_archive_tamper(
    archive_path: &std::path::Path,
    wasm_hex: &str,
    tamper: &ArchiveTamperKind,
) {
    match tamper {
        ArchiveTamperKind::CorruptGzipTail => {
            let mut raw = fs::read(archive_path).expect("read archive");
            if let Some(last) = raw.last_mut() {
                *last ^= 0xFF;
            }
            fs::write(archive_path, raw).expect("write corrupted archive");
        }
        ArchiveTamperKind::TamperWasmLayerInTar => {
            let mut tar = gunzip_file(archive_path);
            let target_path = format!("blobs/sha256/{wasm_hex}");
            let mut offset = 0usize;
            while offset + 512 <= tar.len() {
                let header = &tar[offset..offset + 512];
                if header.iter().all(|&b| b == 0) {
                    break;
                }
                let name_end = header[..100].iter().position(|&b| b == 0).unwrap_or(100);
                let name = std::str::from_utf8(&header[..name_end]).unwrap_or("");
                let size_str = std::str::from_utf8(&header[124..136])
                    .unwrap_or("0")
                    .trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
                let size = usize::from_str_radix(size_str, 8).unwrap_or(0);
                let data_start = offset + 512;
                if name == target_path && size > 0 && data_start < tar.len() {
                    tar[data_start] ^= 0x01;
                    break;
                }
                offset = data_start + size.div_ceil(512) * 512;
            }
            re_gzip_file(archive_path, &tar);
        }
        ArchiveTamperKind::CorruptTarHeaderChecksum => {
            let mut tar = gunzip_file(archive_path);
            if tar.len() >= 156 {
                // Corrupt a non-checksum header byte (mode field) so checksum mismatches.
                tar[100] = if tar[100] == b'0' { b'7' } else { b'0' };
            }
            re_gzip_file(archive_path, &tar);
        }
        ArchiveTamperKind::InjectPathTraversalEntry => {
            let mut tar = gunzip_file(archive_path);
            let content = b"pwned";
            let hdr = build_ustar_header("../escape.txt", content.len(), b'0');
            // Insert before EOF zero blocks.
            let insert_at = tar.len().saturating_sub(1024);
            let mut patched = Vec::with_capacity(tar.len() + 1024);
            patched.extend_from_slice(&tar[..insert_at]);
            patched.extend_from_slice(&hdr);
            patched.extend_from_slice(content);
            patched.resize(patched.len() + (512 - content.len()), 0);
            patched.extend_from_slice(&[0u8; 1024]);
            tar = patched;
            re_gzip_file(archive_path, &tar);
        }
        ArchiveTamperKind::InjectSymlinkEntry => {
            let tar = gunzip_file(archive_path);
            let hdr = build_ustar_header("blobs/sha256/evil-link", 0, b'2');
            let insert_at = tar.len().saturating_sub(1024);
            let mut patched = Vec::with_capacity(tar.len() + 512);
            patched.extend_from_slice(&tar[..insert_at]);
            patched.extend_from_slice(&hdr);
            patched.extend_from_slice(&[0u8; 1024]);
            re_gzip_file(archive_path, &patched);
        }
    }
}

fn arb_oci_bundle_action() -> impl Strategy<Value = OciBundleAction> {
    prop_oneof![
        4 => (any::<u8>(), "[a-z0-9_:-]{3,14}", any::<u8>()).prop_map(
            |(slot, pattern, cap_mask)| OciBundleAction::CreateArtifact {
                slot,
                pattern,
                cap_mask,
            },
        ),
        2 => any::<u8>().prop_map(|slot| OciBundleAction::PackageOciLayout { slot }),
        3 => any::<u8>().prop_map(|slot| OciBundleAction::ExportAirgappedBundle { slot }),
        4 => (any::<u8>(), any::<bool>()).prop_map(|(slot, probe_has_pattern)| {
            OciBundleAction::ImportAndVerifyBundle {
                slot,
                probe_has_pattern,
            }
        }),
        2 => (
            any::<u8>(),
            prop_oneof![
                Just(LayoutTamperTarget::WasmLayerBlob),
                Just(LayoutTamperTarget::ConfigBlob),
                Just(LayoutTamperTarget::ManifestBlob),
                Just(LayoutTamperTarget::OciLayoutVersion),
            ],
        )
            .prop_map(|(slot, target)| OciBundleAction::TamperOciLayout { slot, target }),
        2 => (
            any::<u8>(),
            prop_oneof![
                Just(ArchiveTamperKind::CorruptGzipTail),
                Just(ArchiveTamperKind::TamperWasmLayerInTar),
                Just(ArchiveTamperKind::CorruptTarHeaderChecksum),
                Just(ArchiveTamperKind::InjectPathTraversalEntry),
                Just(ArchiveTamperKind::InjectSymlinkEntry),
            ],
        )
            .prop_map(|(slot, tamper)| OciBundleAction::TamperAirgappedArchive { slot, tamper }),
        2 => any::<u8>().prop_map(|slot| OciBundleAction::ReExportCleanBundle { slot }),
    ]
}

// ===========================================================================
// Proptest Stateful MBT Suites
// ===========================================================================

proptest! {
    #![proptest_config(ProptestConfig::with_cases(36))]

    #[test]
    fn mbt_brownfield_drift_state_convergence(
        provider in arb_cloud_provider(),
        actions in prop::collection::vec(arb_drift_action(), 4..=24),
    ) {
        let mut oracle = DriftModelOracle::new(provider);

        for action in &actions {
            match action {
                DriftAction::CreateCloudResource {
                    kind_idx,
                    slot,
                    tier,
                    encrypted,
                    replicas,
                    env_idx,
                } => {
                    oracle.create_cloud_resource(
                        *kind_idx,
                        *slot,
                        *tier,
                        *encrypted,
                        *replicas,
                        *env_idx,
                    );
                }
                DriftAction::ModifyCloudAttr { slot, mutation } => {
                    oracle.modify_cloud_attr(*slot, mutation);
                }
                DriftAction::DeleteCloudResource { slot } => {
                    oracle.delete_cloud_resource(*slot);
                }
                DriftAction::PartialSyncSlotToTfstate { slot } => {
                    oracle.partial_sync_slot_to_tfstate(*slot);
                }
                DriftAction::SyncToTfstate => {
                    oracle.sync_all_to_tfstate();
                    // Immediately verify zero-diff convergence after full sync.
                    let live = oracle.live_snapshots();
                    let tfstate = oracle.render_tfstate_v4();
                    let report = detect_drift_and_generate_imports(
                        oracle.provider,
                        &live,
                        tfstate.as_deref(),
                    )
                    .expect("post-sync drift scan");
                    prop_assert!(
                        report.findings.is_empty(),
                        "expected zero findings after SyncToTfstate, got {:?}",
                        report.findings
                    );
                    prop_assert!(report.generated_import_hcl.is_empty());
                    prop_assert!(report.zero_diff_ready);
                }
                DriftAction::RunDriftScan => {
                    verify_drift_scan_against_oracle(&oracle, false)?;
                }
                DriftAction::GenerateImportHcl => {
                    verify_drift_scan_against_oracle(&oracle, true)?;
                }
            }
        }

        // Final end-of-sequence verification + full convergence check.
        verify_drift_scan_against_oracle(&oracle, true)?;
        oracle.sync_all_to_tfstate();
        verify_drift_scan_against_oracle(&oracle, true)?;
    }

    #[test]
    fn mbt_multicloud_native_inventory_parse_and_convergence(
        aws_bucket in "[a-z][a-z0-9-]{3,12}",
        gcp_bucket in "[a-z][a-z0-9-]{3,12}",
        azure_acct in "[a-z][a-z0-9]{4,12}",
        env in prop_oneof![Just("dev"), Just("staging"), Just("prod")],
    ) {
        let aws_raw = json!({
            "TypeName": "AWS::S3::Bucket",
            "ResourceDescriptions": [{
                "Identifier": aws_bucket,
                "Properties": json!({
                    "BucketName": aws_bucket,
                    "Tags": [{"Key": "Env", "Value": env}]
                }).to_string()
            }]
        })
        .to_string();

        let gcp_raw = json!({
            "assets": [{
                "name": format!("//storage.googleapis.com/{gcp_bucket}"),
                "assetType": "storage.googleapis.com/Bucket",
                "resource": {
                    "location": "US",
                    "data": { "name": gcp_bucket, "storageClass": "STANDARD" }
                },
                "labels": { "env": env }
            }]
        })
        .to_string();

        let azure_raw = json!({
            "value": [{
                "id": format!("/subscriptions/sub-1/resourceGroups/rg-core/providers/Microsoft.Storage/storageAccounts/{azure_acct}"),
                "name": azure_acct,
                "type": "Microsoft.Storage/storageAccounts",
                "location": "eastus",
                "tags": { "env": env },
                "properties": { "minimumTlsVersion": "TLS1_2" }
            }]
        })
        .to_string();

        for (provider, raw_json, expected_type) in [
            (CloudProvider::Aws, aws_raw, "aws_s3_bucket"),
            (CloudProvider::Gcp, gcp_raw, "google_storage_bucket"),
            (CloudProvider::Azure, azure_raw, "azurerm_storage_account"),
        ] {
            let snapshots = parse_cloud_inventory_json(&raw_json)
                .expect("native cloud inventory must parse");
            prop_assert_eq!(snapshots.len(), 1);
            prop_assert_eq!(&snapshots[0].resource_type, expected_type);

            // Unmanaged before tfstate sync.
            let before = detect_drift_and_generate_imports(provider, &snapshots, None)
                .expect("brownfield scan");
            prop_assert_eq!(before.findings.len(), 1);
            prop_assert_eq!(before.findings[0].kind, DriftKind::UnmanagedInCloud);
            prop_assert!(before.zero_diff_ready);
            prop_assert!(assert_balanced_braces(&before.generated_import_hcl).is_ok());

            // Sync into tfstate v4 -> zero-diff convergence.
            let mut state_attrs = Map::new();
            state_attrs.insert("id".to_string(), Value::String(snapshots[0].resource_id.clone()));
            for (k, v) in &snapshots[0].attributes {
                state_attrs.insert(k.clone(), v.clone());
            }
            let tfstate = json!({
                "version": 4,
                "resources": [{
                    "mode": "managed",
                    "type": snapshots[0].resource_type,
                    "name": "adopted",
                    "instances": [{ "attributes": Value::Object(state_attrs) }]
                }]
            })
            .to_string();

            let after = detect_drift_and_generate_imports(provider, &snapshots, Some(&tfstate))
                .expect("converged scan");
            prop_assert!(after.findings.is_empty());
            prop_assert!(after.generated_import_hcl.is_empty());
            prop_assert!(after.zero_diff_ready);
        }
    }

    #[test]
    fn mbt_multi_rule_cel_policy_and_catalogue_verification(
        actions in prop::collection::vec(arb_policy_catalogue_action(), 5..=24),
    ) {
        let mut oracle = PolicyCatalogueOracle::new();

        for action in &actions {
            match action {
                PolicyCatalogueAction::AddPolicyRule { template, severity } => {
                    oracle.add_rule(template.clone(), *severity);
                }
                PolicyCatalogueAction::RemovePolicyRule { idx } => {
                    oracle.remove_rule(*idx);
                }
                PolicyCatalogueAction::UpdateContext {
                    risk_score,
                    blast_radius,
                    hazard_mask,
                    approval_mask,
                    env_idx,
                    cloud_idx,
                    override_limit,
                } => {
                    oracle.update_context(
                        *risk_score,
                        *blast_radius,
                        *hazard_mask,
                        *approval_mask,
                        *env_idx,
                        *cloud_idx,
                        *override_limit,
                    );
                }
                PolicyCatalogueAction::EvaluatePolicies => {
                    let cel_rules: Vec<PolicyRule> =
                        oracle.rules.iter().map(ModelPolicyRule::to_cel_rule).collect();
                    let doc = oracle.ctx.to_json();
                    let report = evaluate_policies(&cel_rules, &doc)
                        .expect("valid generated CEL policies must evaluate without error");

                    let expected_violations: Vec<(&str, RiskLevel)> = oracle
                        .rules
                        .iter()
                        .filter(|r| !r.eval_oracle(&oracle.ctx))
                        .map(|r| (r.id.as_str(), r.severity))
                        .collect();
                    let expected_max_sev = expected_violations
                        .iter()
                        .map(|(_, sev)| *sev)
                        .max()
                        .unwrap_or(RiskLevel::Low);

                    prop_assert_eq!(report.rules_checked, oracle.rules.len());
                    prop_assert_eq!(report.passed, expected_violations.is_empty());
                    prop_assert_eq!(report.max_severity, expected_max_sev);
                    let actual_violations: Vec<(&str, RiskLevel)> = report
                        .violations
                        .iter()
                        .map(|v| (v.rule_id.as_str(), v.severity))
                        .collect();
                    prop_assert_eq!(actual_violations, expected_violations);
                }
                PolicyCatalogueAction::AddCatalogueComponent {
                    name_idx,
                    license,
                    digest,
                } => {
                    oracle.add_catalogue_component(*name_idx, license, digest);
                }
                PolicyCatalogueAction::TamperCatalogueEntry { idx, tamper } => {
                    oracle.tamper_catalogue_entry(*idx, tamper);
                }
                PolicyCatalogueAction::RepairCatalogue => {
                    oracle.repair_catalogue();
                    prop_assert!(audit_catalogue_entries(&oracle.catalogue).is_ok());
                    prop_assert!(verify_catalogue_digests(&oracle.catalogue).is_ok());
                }
                PolicyCatalogueAction::AuditCatalogue => {
                    let digest_res = verify_catalogue_digests(&oracle.catalogue);
                    let audit_res = audit_catalogue_entries(&oracle.catalogue);
                    prop_assert_eq!(
                        digest_res.is_ok(),
                        oracle.expected_digests_valid(),
                        "digest verification mismatch: res={:?}",
                        digest_res
                    );
                    prop_assert_eq!(
                        audit_res.is_ok(),
                        oracle.expected_catalogue_audit_ok(),
                        "catalogue audit mismatch: res={:?}",
                        audit_res
                    );
                }
            }
        }
    }

    #[test]
    fn mbt_airgapped_oci_bundle_export_import_roundtrip(
        actions in prop::collection::vec(arb_oci_bundle_action(), 4..=18),
    ) {
        let mut oracle = OciBundleOracle::new();

        for action in &actions {
            match action {
                OciBundleAction::CreateArtifact {
                    slot,
                    pattern,
                    cap_mask,
                } => {
                    oracle.create_artifact(*slot, pattern, *cap_mask);
                }
                OciBundleAction::PackageOciLayout { slot } => {
                    let slot = *slot % 4;
                    let layout_dir = oracle.next_dir(&format!("layout-s{slot}"));
                    let Some(rec) = oracle.artifacts.get_mut(&slot) else {
                        continue;
                    };
                    let meta = package_wasm_oci_layout(&layout_dir, &rec.manifest, &rec.wasm_bytes)
                        .expect("package valid Wasm OCI layout");
                    prop_assert_eq!(
                        &meta.wasm_layer_digest,
                        &format!("sha256:{}", rec.expected_wasm_sha256)
                    );
                    let (loaded_manifest, loaded_wasm) =
                        load_wasm_oci_layout(&layout_dir).expect("load clean OCI layout");
                    prop_assert_eq!(&loaded_manifest, &rec.manifest);
                    prop_assert_eq!(&loaded_wasm, &rec.wasm_bytes);

                    rec.layout_dir = Some(layout_dir);
                    rec.layout_meta = Some(meta);
                    rec.layout_tampered = false;
                }
                OciBundleAction::ExportAirgappedBundle { slot } => {
                    let slot = *slot % 4;
                    let staging_dir = oracle.next_dir(&format!("stage-s{slot}"));
                    let archive_path = oracle
                        .next_dir(&format!("bundle-s{slot}"))
                        .with_extension("tar.gz");
                    let Some(rec) = oracle.artifacts.get_mut(&slot) else {
                        continue;
                    };
                    let meta = export_airgapped_oci_bundle(
                        &staging_dir,
                        &archive_path,
                        &rec.manifest,
                        &rec.wasm_bytes,
                    )
                    .expect("export air-gapped OCI .tar.gz bundle");
                    prop_assert!(archive_path.exists());
                    prop_assert_eq!(
                        &meta.wasm_layer_digest,
                        &format!("sha256:{}", rec.expected_wasm_sha256)
                    );
                    rec.archive_path = Some(archive_path);
                    rec.archive_meta = Some(meta);
                    rec.archive_tampered = false;
                }
                OciBundleAction::ImportAndVerifyBundle {
                    slot,
                    probe_has_pattern,
                } => {
                    let slot = *slot % 4;
                    let extract_dir = oracle.next_dir(&format!("extract-s{slot}"));
                    let Some(rec) = oracle.artifacts.get(&slot).cloned() else {
                        continue;
                    };
                    let Some(archive_path) = rec.archive_path.as_ref() else {
                        continue;
                    };

                    let res = import_airgapped_oci_bundle(archive_path, &extract_dir);
                    if rec.archive_tampered {
                        prop_assert!(
                            matches!(
                                res,
                                Err(DriftError::OciLayout(_))
                                    | Err(DriftError::OciRegistry(_))
                                    | Err(DriftError::WasmVerificationFailed { .. })
                            ),
                            "tampered archive must be rejected, got {:?}",
                            res
                        );
                        // In-memory verification must never leave partial extracted files behind.
                        prop_assert!(
                            !extract_dir.exists(),
                            "tampered import must not write files to extract_dir"
                        );
                    } else {
                        let (loaded_manifest, loaded_wasm) =
                            res.expect("clean air-gapped bundle must import cleanly");
                        prop_assert_eq!(&loaded_manifest, &rec.manifest);
                        prop_assert_eq!(&loaded_wasm, &rec.wasm_bytes);
                        prop_assert_eq!(sha256_hex(&loaded_wasm), rec.expected_wasm_sha256);

                        // Reloading from extracted OCI Image Layout must also be bit-exact.
                        let (reloaded_manifest, reloaded_wasm) =
                            load_wasm_oci_layout(&extract_dir)
                                .expect("load extracted OCI Image Layout");
                        prop_assert_eq!(&reloaded_manifest, &rec.manifest);
                        prop_assert_eq!(&reloaded_wasm, &rec.wasm_bytes);

                        // Execute the roundtripped Wasm binary in Wasmtime to confirm functional fidelity.
                        let pattern_str = String::from_utf8_lossy(&rec.pattern);
                        let payload = if *probe_has_pattern {
                            format!("{{\"note\":\"prefix-{pattern_str}-suffix\"}}")
                        } else {
                            // Use uppercase letters that cannot match lowercase `[a-z0-9_:-]` patterns.
                            "{\"NOTE\":\"SAFEPAYLOAD\"}".to_string()
                        };
                        let outcome = execute_wasm_check(
                            &loaded_manifest,
                            &loaded_wasm,
                            payload.as_bytes(),
                            DEFAULT_WASM_MAX_FUEL,
                        )
                        .expect("execute roundtripped Wasm check");
                        prop_assert_eq!(outcome.passed, !*probe_has_pattern);
                        prop_assert!(outcome.fuel_consumed > 0);
                    }
                }
                OciBundleAction::TamperOciLayout { slot, target } => {
                    let slot = *slot % 4;
                    let Some(rec) = oracle.artifacts.get_mut(&slot) else {
                        continue;
                    };
                    let (Some(layout_dir), Some(meta)) = (&rec.layout_dir, &rec.layout_meta) else {
                        continue;
                    };
                    let blobs_dir = layout_dir.join("blobs").join("sha256");
                    match target {
                        LayoutTamperTarget::WasmLayerBlob => {
                            let hex = meta
                                .wasm_layer_digest
                                .strip_prefix("sha256:")
                                .unwrap_or(&meta.wasm_layer_digest);
                            let p = blobs_dir.join(hex);
                            let mut bytes = fs::read(&p).expect("read wasm blob");
                            if let Some(b) = bytes.last_mut() {
                                *b ^= 0x5A;
                            }
                            fs::write(&p, bytes).expect("write tampered wasm blob");
                        }
                        LayoutTamperTarget::ConfigBlob => {
                            let hex = meta
                                .config_digest
                                .strip_prefix("sha256:")
                                .unwrap_or(&meta.config_digest);
                            let p = blobs_dir.join(hex);
                            fs::write(&p, b"{}").expect("write tampered config blob");
                        }
                        LayoutTamperTarget::ManifestBlob => {
                            let hex = meta
                                .manifest_digest
                                .strip_prefix("sha256:")
                                .unwrap_or(&meta.manifest_digest);
                            let p = blobs_dir.join(hex);
                            fs::write(&p, b"{}").expect("write tampered manifest blob");
                        }
                        LayoutTamperTarget::OciLayoutVersion => {
                            fs::write(
                                layout_dir.join("oci-layout"),
                                br#"{"imageLayoutVersion":"9.9.9"}"#,
                            )
                            .expect("write unsupported oci-layout version");
                        }
                    }
                    rec.layout_tampered = true;
                    let res = load_wasm_oci_layout(layout_dir);
                    prop_assert!(
                        res.is_err(),
                        "tampered OCI layout ({target:?}) must be rejected"
                    );
                }
                OciBundleAction::TamperAirgappedArchive { slot, tamper } => {
                    let slot = *slot % 4;
                    let Some(rec) = oracle.artifacts.get_mut(&slot) else {
                        continue;
                    };
                    let Some(archive_path) = rec.archive_path.as_ref() else {
                        continue;
                    };
                    if !rec.archive_tampered {
                        apply_archive_tamper(archive_path, &rec.expected_wasm_sha256, tamper);
                        rec.archive_tampered = true;
                    }
                }
                OciBundleAction::ReExportCleanBundle { slot } => {
                    let slot = *slot % 4;
                    let staging_dir = oracle.next_dir(&format!("reexport-stage-s{slot}"));
                    let archive_path = oracle
                        .next_dir(&format!("reexport-bundle-s{slot}"))
                        .with_extension("tar.gz");
                    let Some(rec) = oracle.artifacts.get_mut(&slot) else {
                        continue;
                    };
                    let meta = export_airgapped_oci_bundle(
                        &staging_dir,
                        &archive_path,
                        &rec.manifest,
                        &rec.wasm_bytes,
                    )
                    .expect("re-export clean bundle");
                    rec.archive_path = Some(archive_path);
                    rec.archive_meta = Some(meta);
                    rec.archive_tampered = false;
                }
            }
        }
    }
}
